//! G5 witnesses through the desktop surface.
//!
//! - A run started from the desktop reaches a LOCAL FIXTURE Ollama HTTP server
//!   (test-only) and a canary generated at test time appears in the model
//!   request (the route is real: the fixture sees a POST /api/chat). A negative
//!   control with no Ollama route makes no model request and abstains.
//! - Concurrent decisions on one request through `decide_and_record`: exactly
//!   one wins, the log holds exactly one decision.
//! - A permit approved with a short TTL is refused on use after it expires.

use aidens_cli::AgentOllamaRouteV1;
use aidens_desktop::approvals::{decide_and_record, DecisionErrorV1, OperatorChoiceV1};
use aidens_desktop::runs::RunRouteV1;
use aidens_desktop::workspace::load_decisions;
use aidens_desktop::{router, DesktopConfigV1, DesktopWorkspaceV1};
use anyhow::{anyhow, Result};
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:7878";
const SESSION: &str = "session-token-for-tests";
const FORM: &str = "form-token-for-tests";

fn unique_root(name: &str) -> Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "aidens-desktop-rt-{name}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root)?;
    Ok(root)
}

fn app_with(
    root: &std::path::Path,
    run_route: RunRouteV1,
    permit_ttl_seconds: i64,
) -> Result<(Router, DesktopWorkspaceV1)> {
    let workspace = DesktopWorkspaceV1::at(root);
    workspace.ensure_dirs()?;
    let config = DesktopConfigV1 {
        workspace: workspace.clone(),
        operator: "josh".into(),
        allowed_hosts: vec![HOST.into()],
        session_token: SESSION.into(),
        form_token: FORM.into(),
        run_route,
        permit_ttl_seconds,
    };
    Ok((router(config), workspace))
}

async fn post_form(app: &Router, path: &str, form: &str) -> Result<(StatusCode, String)> {
    let request = Request::post(path)
        .header(header::HOST, HOST)
        .header(header::COOKIE, format!("aidens_session={SESSION}"))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(form.to_string()))?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
    let body = String::from_utf8_lossy(&bytes).to_string();
    Ok((status, if location.is_empty() { body } else { location }))
}

async fn get_page(app: &Router, path: &str) -> Result<(StatusCode, String)> {
    let request = Request::get(path)
        .header(header::HOST, HOST)
        .header(header::COOKIE, format!("aidens_session={SESSION}"))
        .body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
    Ok((status, String::from_utf8_lossy(&bytes).to_string()))
}

fn enc(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn create_local_agent(workspace: &DesktopWorkspaceV1) -> Result<()> {
    aidens_cli::agent_new_command(
        "local-coding",
        &workspace.agent_dir("local-coding")?.display().to_string(),
    )
    .map(|_| ())
    .map_err(|e| anyhow!("agent new: {e:#}"))
}

/// Test-only fixture for the Ollama `/api/chat` endpoint. Records every request
/// body on a channel and answers with a fixed assistant message. It serves until
/// `deadline`, so it never blocks a test forever.
fn spawn_ollama_fixture(deadline: Duration) -> Result<(String, std::sync::mpsc::Receiver<String>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    listener.set_nonblocking(true)?;
    let base_url = format!("http://{}", listener.local_addr()?);
    let (sender, receiver): (Sender<String>, _) = channel();
    std::thread::spawn(move || {
        let started = Instant::now();
        while started.elapsed() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let body = read_http_body(&mut stream);
                    let _ = sender.send(body);
                    let reply = r#"{"message":{"role":"assistant","content":"fixture ack"},"done":true,"prompt_eval_count":3,"eval_count":2}"#;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        reply.len(),
                        reply
                    );
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
    });
    Ok((base_url, receiver))
}

fn read_http_body(stream: &mut std::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        if let Some(head_end) = find(&buf, b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
            let want = head
                .lines()
                .find_map(|l| {
                    l.strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            if buf.len() >= head_end + 4 + want {
                return String::from_utf8_lossy(&buf[head_end + 4..head_end + 4 + want])
                    .to_string();
            }
        }
    }
    String::from_utf8_lossy(&buf).to_string()
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn first_pending_link(approvals_html: &str) -> Result<String> {
    approvals_html
        .match_indices("href=\"/approvals/")
        .filter_map(|(index, _)| approvals_html[index + 6..].split('"').next())
        .find(|link| !link.ends_with("/decide") && !link.ends_with("/revoke"))
        .map(str::to_string)
        .ok_or_else(|| anyhow!("no approval link on the approvals page"))
}

/// Undo the `url_part` percent-encoding used in approval links.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&text[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// True if any run report/bundle under `runs_dir` records `provider_route` = `route`.
fn some_run_recorded_route(runs_dir: &std::path::Path, route: &str) -> Result<bool> {
    let needle = format!("\"provider_route\":\"{route}\"");
    for entry in std::fs::read_dir(runs_dir)? {
        let dir = entry?.path();
        for name in ["run-report.json", "run-bundle.json"] {
            let path = dir.join(name);
            if path.is_file() {
                let text: String = std::fs::read_to_string(&path)?.split_whitespace().collect();
                if text.contains(&needle) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// A desktop-started run with a configured Ollama route reaches the fixture
/// model and the canary generated at test time is in the request. Negative
/// control: a run with no Ollama route on the same kind of agent makes no
/// model request at all, so no canary can reach it.
#[tokio::test]
async fn desktop_run_reaches_local_ollama_fixture_with_canary() -> Result<()> {
    let canary = format!(
        "CANARY-{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos(),
        std::process::id()
    );
    let (base_url, requests) = spawn_ollama_fixture(Duration::from_secs(60))?;
    let root = unique_root("route")?;
    let route = RunRouteV1 {
        ollama: Some(AgentOllamaRouteV1 {
            model: "fixture-model".into(),
            base_url: base_url.clone(),
            probe_receipt: None,
        }),
        memory_store_root: None,
    };
    let (app, workspace) = app_with(&root, route, 900)?;
    create_local_agent(&workspace)?;

    let task = format!("Summarise the note {canary}");
    let (status, location) = post_form(
        &app,
        "/runs",
        &format!("form_token={FORM}&agent=local-coding&task={}", enc(&task)),
    )
    .await?;
    anyhow::ensure!(
        status == StatusCode::SEE_OTHER,
        "run start status {status}: {location}"
    );
    let run_url = location;
    let (_, _page) = get_page(&app, &run_url).await?;
    anyhow::ensure!(
        some_run_recorded_route(&workspace.runs_dir, "ollama")?,
        "no run report or bundle records provider_route = ollama"
    );

    let body = requests
        .recv_timeout(Duration::from_secs(20))
        .map_err(|_| {
            anyhow!("the Ollama fixture received no request: the route never reached the wire")
        })?;
    anyhow::ensure!(
        body.contains(&canary),
        "canary {canary} did not reach the model request: {body}"
    );
    anyhow::ensure!(
        body.contains("\"model\":\"fixture-model\""),
        "model not bound to the route: {body}"
    );
    println!(
        "POSITIVE canary={canary} model-request-bytes={}",
        body.len()
    );
    std::fs::remove_dir_all(&root).ok();
    Ok(())
}

#[tokio::test]
async fn desktop_run_without_ollama_route_abstains_and_sends_nothing() -> Result<()> {
    let canary = format!("CANARY-NEG-{}", std::process::id());
    let (base_url, requests) = spawn_ollama_fixture(Duration::from_secs(20))?;
    let _ = base_url; // the fixture exists but is NOT configured on the desktop
    let root = unique_root("noroute")?;
    let (app, workspace) = app_with(&root, RunRouteV1::default(), 900)?;
    create_local_agent(&workspace)?;
    let task = format!("Summarise the note {canary}");
    let (status, location) = post_form(
        &app,
        "/runs",
        &format!("form_token={FORM}&agent=local-coding&task={}", enc(&task)),
    )
    .await?;
    anyhow::ensure!(
        status == StatusCode::SEE_OTHER,
        "run start status {status}: {location}"
    );
    let (_, page) = get_page(&app, &location).await?;
    anyhow::ensure!(
        !page.contains("outcome-succeeded"),
        "a local agent with no route must not succeed through a mock"
    );
    anyhow::ensure!(
        requests.recv_timeout(Duration::from_millis(500)).is_err(),
        "no Ollama request may be sent without a configured route"
    );
    println!("NEGATIVE: no route configured -> no model request; run did not succeed");
    std::fs::remove_dir_all(&root).ok();
    Ok(())
}

/// D-G5 atomic decide with real concurrency: eight threads race to decide the
/// same pending request through the owner-locked check+append. Exactly one
/// wins; the rest get AlreadyDecided; the decision log holds exactly one decision.
#[tokio::test]
async fn concurrent_decisions_exactly_one_wins_and_log_has_one_decision() -> Result<()> {
    let root = unique_root("race")?;
    let (app, workspace) = app_with(&root, RunRouteV1::default(), 900)?;
    create_local_agent(&workspace)?;
    // Pin to mock so the run produces a pending approval deterministically.
    let spec_path = workspace.agent_dir("local-coding")?.join("agent.json");
    let mut spec: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&spec_path)?)?;
    spec["provider_policy"]["provider"] = serde_json::json!("mock");
    std::fs::write(&spec_path, serde_json::to_string_pretty(&spec)?)?;
    let (status, location) = post_form(
        &app,
        "/runs",
        &format!(
            "form_token={FORM}&agent=local-coding&task={}",
            enc("Apply a bounded patch to README.md")
        ),
    )
    .await?;
    anyhow::ensure!(
        status == StatusCode::SEE_OTHER,
        "run start: {status} {location}"
    );
    let (_, approvals) = get_page(&app, "/approvals").await?;
    let link = first_pending_link(&approvals)?;
    let parts: Vec<&str> = link.trim_start_matches("/approvals/").split('/').collect();
    anyhow::ensure!(parts.len() == 2, "unexpected approval link {link}");
    let (run_dir, request_id) = (percent_decode(parts[0]), percent_decode(parts[1]));

    const THREADS: usize = 8;
    let barrier = Arc::new(Barrier::new(THREADS));
    let handles: Vec<_> = (0..THREADS)
        .map(|index| {
            let workspace = workspace.clone();
            let barrier = barrier.clone();
            let run_dir = run_dir.clone();
            let request_id = request_id.clone();
            std::thread::spawn(move || {
                let choice = if index % 2 == 0 {
                    OperatorChoiceV1::Approve
                } else {
                    OperatorChoiceV1::Deny
                };
                barrier.wait();
                decide_and_record(&workspace, &run_dir, &request_id, choice, "josh", 900)
            })
        })
        .collect();
    let outcomes: Vec<_> = handles
        .into_iter()
        .map(|h| h.join().map_err(|_| anyhow!("decision thread panicked")))
        .collect::<Result<Vec<_>>>()?;
    let winners = outcomes.iter().filter(|o| o.is_ok()).count();
    let conflicts = outcomes
        .iter()
        .filter(|o| matches!(o, Err(DecisionErrorV1::AlreadyDecided { .. })))
        .count();
    let other: Vec<String> = outcomes
        .iter()
        .filter_map(|o| match o {
            Err(DecisionErrorV1::AlreadyDecided { .. }) | Ok(_) => None,
            Err(e) => Some(e.to_string()),
        })
        .collect();
    eprintln!(
        "RACE outcomes: {:?}",
        outcomes
            .iter()
            .map(|o| match o {
                Ok(d) => format!("ok:{}", d.decision_id.as_str()),
                Err(e) => format!("err:{e}"),
            })
            .collect::<Vec<_>>()
    );
    anyhow::ensure!(winners == 1, "exactly one decision must win, got {winners}");
    anyhow::ensure!(
        conflicts == THREADS - 1,
        "the other {} must be AlreadyDecided, got {conflicts}; other={other:?}",
        THREADS - 1
    );
    let log = load_decisions(&workspace)?;
    anyhow::ensure!(log.chain_verified, "decision log chain must verify");
    anyhow::ensure!(
        log.decisions.len() == 1,
        "decision log must hold exactly one decision, has {}",
        log.decisions.len()
    );
    println!(
        "RACE: winners={winners} already_decided={conflicts} log_decisions={}",
        log.decisions.len()
    );
    std::fs::remove_dir_all(&root).ok();
    Ok(())
}

/// Default TTL is enforced on use: a permit approved with a 1-second TTL is
/// refused when the same run is started after expiry, and the patch does not apply.
#[tokio::test]
async fn permit_is_refused_on_use_after_its_ttl_expires() -> Result<()> {
    let root = unique_root("ttl")?;
    let (app, workspace) = app_with(&root, RunRouteV1::default(), 1)?;
    create_local_agent(&workspace)?;
    let spec_path = workspace.agent_dir("local-coding")?.join("agent.json");
    let mut spec: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&spec_path)?)?;
    spec["provider_policy"]["provider"] = serde_json::json!("mock");
    std::fs::write(&spec_path, serde_json::to_string_pretty(&spec)?)?;
    let task = "Apply a bounded patch to README.md";
    let (_, _) = post_form(
        &app,
        "/runs",
        &format!("form_token={FORM}&agent=local-coding&task={}", enc(task)),
    )
    .await?;
    let (_, approvals) = get_page(&app, "/approvals").await?;
    let link = first_pending_link(&approvals)?;
    let (status, location) = post_form(
        &app,
        &format!("{link}/decide"),
        &format!("form_token={FORM}&choice=approve"),
    )
    .await?;
    anyhow::ensure!(
        status == StatusCode::SEE_OTHER,
        "approve: {status} {location}"
    );
    let decision = load_decisions(&workspace)?
        .decisions
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("no decision"))?;
    let grant = decision
        .permit_grant
        .clone()
        .ok_or_else(|| anyhow!("no grant"))?;
    let expires = grant
        .expires_at
        .ok_or_else(|| anyhow!("desktop permit must expire"))?;
    println!(
        "TTL: granted_at={} expires_at={}",
        grant.granted_at, expires
    );
    // Positive control: before expiry the same permit lets the patch apply.
    let (status, location) = post_form(
        &app,
        "/runs",
        &format!(
            "form_token={FORM}&agent=local-coding&task={}&permit={}",
            enc(task),
            enc(decision.decision_id.as_str())
        ),
    )
    .await?;
    anyhow::ensure!(
        status == StatusCode::SEE_OTHER,
        "pre-expiry run: {status} {location}"
    );
    let (_, before) = get_page(&app, &location).await?;
    anyhow::ensure!(
        before.contains("outcome-succeeded"),
        "positive control failed: the permit did not apply before expiry"
    );
    println!("TTL positive control: permit applied before expiry");
    // Wait past expiry (1 s TTL plus margin).
    std::thread::sleep(Duration::from_millis(2500));
    let (status, location) = post_form(
        &app,
        "/runs",
        &format!(
            "form_token={FORM}&agent=local-coding&task={}&permit={}",
            enc(task),
            enc(decision.decision_id.as_str())
        ),
    )
    .await?;
    anyhow::ensure!(
        status == StatusCode::SEE_OTHER,
        "run start: {status} {location}"
    );
    let (_, page) = get_page(&app, &location).await?;
    anyhow::ensure!(
        !page.contains("outcome-succeeded"),
        "an expired permit must not let the patch apply"
    );
    println!("EXPIRY: run after expiry did not succeed (expired permit refused)");
    std::fs::remove_dir_all(&root).ok();
    Ok(())
}
