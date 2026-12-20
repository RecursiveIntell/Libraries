//! End-to-end through the app's HTTP surface with a real workspace: create an
//! agent, start a run that asks for permits, approve one through the app,
//! start a second run with that permit, and read the queue and schedules.

use aidens_contracts::CanonicalToolSideEffectClass;
use aidens_daemon_kit::DaemonControllerV1;
use aidens_desktop::workspace::load_decisions;
use aidens_desktop::{router, DesktopConfigV1, DesktopWorkspaceV1};
use anyhow::{anyhow, bail, Result};
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use std::path::PathBuf;
use tower::ServiceExt;

const HOST: &str = "127.0.0.1:7878";
const SESSION: &str = "session-token-for-tests";
const FORM: &str = "form-token-for-tests";

fn temp_workspace(name: &str) -> Result<PathBuf> {
    let root = std::env::temp_dir().join(format!("aidens-desktop-{name}-{}", std::process::id()));
    if root.exists() {
        std::fs::remove_dir_all(&root)?;
    }
    std::fs::create_dir_all(&root)?;
    Ok(root)
}

fn app(root: &std::path::Path) -> Result<(Router, DesktopWorkspaceV1)> {
    let workspace = DesktopWorkspaceV1::at(root);
    workspace.ensure_dirs()?;
    let config = DesktopConfigV1 {
        workspace: workspace.clone(),
        operator: "josh".into(),
        allowed_hosts: vec![HOST.into()],
        session_token: SESSION.into(),
        form_token: FORM.into(),
        run_route: Default::default(),
        permit_ttl_seconds: 900,
    };
    Ok((router(config), workspace))
}

struct Reply {
    status: StatusCode,
    location: Option<String>,
    set_cookie: Option<String>,
    csp: Option<String>,
    body: String,
}

async fn send(app: &Router, request: Request<Body>) -> Result<Reply> {
    let response = app.clone().oneshot(request).await?;
    let header_text = |name: header::HeaderName| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    let status = response.status();
    let location = header_text(header::LOCATION);
    let set_cookie = header_text(header::SET_COOKIE);
    let csp = header_text(header::CONTENT_SECURITY_POLICY);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
    Ok(Reply {
        status,
        location,
        set_cookie,
        csp,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

fn get(path: &str) -> Result<Request<Body>> {
    Ok(Request::get(path)
        .header(header::HOST, HOST)
        .header(header::COOKIE, format!("aidens_session={SESSION}"))
        .body(Body::empty())?)
}

fn post(path: &str, form: &str) -> Result<Request<Body>> {
    Ok(Request::post(path)
        .header(header::HOST, HOST)
        .header(header::ORIGIN, format!("http://{HOST}"))
        .header(header::COOKIE, format!("aidens_session={SESSION}"))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(form.to_string()))?)
}

fn location(reply: &Reply) -> Result<String> {
    if reply.status != StatusCode::SEE_OTHER {
        bail!("expected a redirect, got {}: {}", reply.status, reply.body);
    }
    reply
        .location
        .clone()
        .ok_or_else(|| anyhow!("redirect without Location"))
}

fn enc(text: &str) -> String {
    aidens_desktop::html::url_part(text)
}

#[tokio::test]
async fn session_host_and_form_checks_guard_every_request() -> Result<()> {
    let root = temp_workspace("guard")?;
    let (app, _) = app(&root)?;

    let anonymous = Request::get("/")
        .header(header::HOST, HOST)
        .body(Body::empty())?;
    assert_eq!(
        send(&app, anonymous).await?.status,
        StatusCode::UNAUTHORIZED
    );

    let with_token = Request::get(format!("/approvals?token={SESSION}"))
        .header(header::HOST, HOST)
        .body(Body::empty())?;
    let reply = send(&app, with_token).await?;
    assert_eq!(location(&reply)?, "/approvals");
    let cookie = reply.set_cookie.unwrap_or_default();
    assert!(
        cookie.contains(SESSION)
            && cookie.contains("HttpOnly")
            && cookie.contains("SameSite=Strict")
    );

    let wrong_token = Request::get("/?token=nope")
        .header(header::HOST, HOST)
        .body(Body::empty())?;
    assert_eq!(
        send(&app, wrong_token).await?.status,
        StatusCode::UNAUTHORIZED
    );

    let rebinding = Request::get("/")
        .header(header::HOST, "attacker.example:7878")
        .header(header::COOKIE, format!("aidens_session={SESSION}"))
        .body(Body::empty())?;
    assert_eq!(
        send(&app, rebinding).await?.status,
        StatusCode::MISDIRECTED_REQUEST
    );

    let page = send(&app, get("/")?).await?;
    assert_eq!(page.status, StatusCode::OK);
    let csp = page.csp.unwrap_or_default();
    assert!(csp.contains("default-src 'none'") && !csp.contains("script-src"));
    assert!(!page.body.contains("<script"));

    let no_form_token = send(
        &app,
        post("/profiles/select", "profile=research-workbench")?,
    )
    .await?;
    assert_eq!(no_form_token.status, StatusCode::FORBIDDEN);

    let cross_origin = Request::post("/profiles/select")
        .header(header::HOST, HOST)
        .header(header::ORIGIN, "http://attacker.example")
        .header(header::COOKIE, format!("aidens_session={SESSION}"))
        .body(Body::from(format!(
            "form_token={FORM}&profile=research-workbench"
        )))?;
    assert_eq!(
        send(&app, cross_origin).await?.status,
        StatusCode::FORBIDDEN
    );

    let selected = send(
        &app,
        post(
            "/profiles/select",
            &format!("form_token={FORM}&profile=research-workbench"),
        )?,
    )
    .await?;
    assert_eq!(location(&selected)?, "/profiles?done=profile");
    let profiles = send(&app, get("/profiles")?).await?;
    assert!(
        profiles.body.contains("profile: <b>research-workbench</b>")
            || profiles.body.contains("research-workbench")
    );
    assert!(profiles
        .body
        .contains("The agent runner does not accept this profile yet"));

    std::fs::remove_dir_all(&root)?;
    Ok(())
}

#[tokio::test]
async fn approve_through_the_app_then_run_with_the_permit() -> Result<()> {
    let root = temp_workspace("flow")?;
    let (app, workspace) = app(&root)?;

    // Create an agent from the template.
    let created = send(
        &app,
        post("/agents", &format!("form_token={FORM}&name=local-coding"))?,
    )
    .await?;
    assert_eq!(location(&created)?, "/runs/new?done=agent");
    // D-G2: the `local` provider route no longer runs the mock fixture. This test drives
    // the approval/permit UI flow, which is provider-independent, so pin the agent's
    // provider policy to explicit mock. Production desktop code is unchanged.
    let spec_path = workspace.agent_dir("local-coding")?.join("agent.json");
    let mut spec_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&spec_path)?)?;
    spec_json["provider_policy"]["provider"] = serde_json::json!("mock");
    std::fs::write(&spec_path, serde_json::to_string_pretty(&spec_json)?)?;
    let start_page = send(&app, get("/runs/new")?).await?;
    assert!(start_page.body.contains("value=\"local-coding\""));

    // First run: the task asks to apply a patch, which needs a permit.
    let task = "Apply a bounded patch to README.md <script>alert(1)</script>";
    let started = send(
        &app,
        post(
            "/runs",
            &format!("form_token={FORM}&agent=local-coding&task={}", enc(task)),
        )?,
    )
    .await?;
    let first_run_url = location(&started)?;
    assert!(first_run_url.starts_with("/runs/") && first_run_url.ends_with("?done=started"));
    let first_run = send(&app, get(&first_run_url)?).await?;
    assert_eq!(first_run.status, StatusCode::OK);
    assert!(first_run
        .body
        .contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(!first_run.body.contains("<script>alert(1)"));
    assert!(first_run.body.contains("aidens:patch-apply:1"));
    assert!(first_run
        .body
        .contains("<span class=\"ok\">verified</span>"));

    // The approvals screen lists the pending patch-apply request.
    let approvals = send(&app, get("/approvals")?).await?;
    let links = approvals
        .body
        .match_indices("href=\"/approvals/")
        .filter_map(|(index, _)| approvals.body[index + 6..].split('"').next())
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut patch_review = None;
    for link in links {
        let page = send(&app, get(&link)?).await?;
        if page.body.contains("aidens:patch-apply:1") && page.body.contains("Approve this permit") {
            patch_review = Some(link);
            break;
        }
    }
    let patch_review =
        patch_review.ok_or_else(|| anyhow!("no pending patch-apply request to review"))?;
    let decide = format!("{patch_review}/decide");

    // Guarded: no form token, and an unknown choice, both refused.
    assert_eq!(
        send(&app, post(&decide, "choice=approve")?).await?.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(
            &app,
            post(&decide, &format!("form_token={FORM}&choice=maybe"))?
        )
        .await?
        .status,
        StatusCode::BAD_REQUEST
    );

    // Approve.
    let approved = send(
        &app,
        post(&decide, &format!("form_token={FORM}&choice=approve"))?,
    )
    .await?;
    assert_eq!(
        location(&approved)?,
        format!("{patch_review}?done=approved")
    );
    let log = load_decisions(&workspace)?;
    assert!(log.chain_verified);
    assert_eq!(log.decisions.len(), 1);
    let decision = &log.decisions[0];
    assert!(decision.approved);
    let grant = decision
        .permit_grant
        .as_ref()
        .ok_or_else(|| anyhow!("approval without grant"))?;
    assert_eq!(grant.tool_id, "aidens:patch-apply:1");
    assert_eq!(grant.granted_by, "josh");

    // A second decision on the same request is refused.
    let again = send(
        &app,
        post(&decide, &format!("form_token={FORM}&choice=deny"))?,
    )
    .await?;
    // D-G5: an already-decided request is a typed conflict, not a 500.
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert!(again.body.contains("already decided"));
    assert_eq!(load_decisions(&workspace)?.decisions.len(), 1);

    // The reviewed request now offers a run with this permit.
    let reviewed = send(&app, get(&patch_review)?).await?;
    assert!(reviewed.body.contains("Start a run with this permit"));
    assert!(reviewed.body.contains(decision.decision_id.as_str()));

    // Second run with the permit attached: the patch applies.
    let second = send(
        &app,
        post(
            "/runs",
            &format!(
                "form_token={FORM}&agent=local-coding&task={}&permit={}",
                enc("Apply a bounded patch to README.md"),
                enc(decision.decision_id.as_str())
            ),
        )?,
    )
    .await?;
    let second_url = location(&second)?;
    let second_run = send(&app, get(&second_url)?).await?;
    assert!(
        second_run.body.contains("outcome-succeeded"),
        "second run did not succeed: {}",
        second_run.body
    );
    assert!(second_run.body.contains(grant.permit_id.as_str()));
    assert!(second_run.body.contains("Permit use"));
    // The run-checks request is the same content-derived request in both
    // runs, so it is listed once as pending.
    assert!(second_run.body.contains("Approvals (1)"));

    // Attaching an unknown permit is refused before anything runs.
    let bogus = send(
        &app,
        post(
            "/runs",
            &format!(
                "form_token={FORM}&agent=local-coding&task=apply&permit=approval-decision%3Anope"
            ),
        )?,
    )
    .await?;
    assert_eq!(bogus.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(bogus.body.contains("no recorded approval decision"));

    std::fs::remove_dir_all(&root)?;
    Ok(())
}

#[tokio::test]
async fn queue_and_schedules_are_read_from_the_daemon_queue() -> Result<()> {
    let root = temp_workspace("queue")?;
    let (app, workspace) = app(&root)?;

    let empty = send(&app, get("/queue")?).await?;
    assert!(empty.body.contains("No queue log at"));
    assert!(empty.body.contains("No schedule files"));

    let namespace = DaemonControllerV1::namespace(
        &workspace.queue.root,
        workspace.queue.name.clone(),
        workspace.queue.owner.clone(),
    );
    let daemon = DaemonControllerV1::open(&workspace.queue.root, namespace, "daemon")?;
    let due_at =
        chrono::DateTime::parse_from_rfc3339("2026-12-18T09:00:00Z")?.with_timezone(&chrono::Utc);
    daemon.enqueue_schedule_occurrence(
        "nightly",
        "2026-12-18T09:00Z",
        due_at,
        serde_json::json!({"task": "list files"}),
        CanonicalToolSideEffectClass::ReadOnly,
    )?;
    std::fs::write(
        workspace.schedules_dir.join("nightly.json"),
        r#"{"schedule_id":"nightly","rule":{"kind":"interval","anchor":"2026-12-01T09:00:00Z","every_seconds":86400}}"#,
    )?;
    std::fs::write(workspace.schedules_dir.join("broken.json"), "{not json")?;

    let page = send(&app, get("/queue")?).await?;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("1 queued"));
    assert!(page.body.contains("nightly"));
    assert!(page.body.contains("every 86400s"));
    assert!(page.body.contains("cannot parse"));

    std::fs::remove_dir_all(&root)?;
    Ok(())
}

/// D-G5 revoke route: a revoke POST without a form token is refused, a
/// cross-origin revoke is refused, and a revoke that is accepted is recorded
/// in the owner log and refuses the permit on its next use.
#[tokio::test]
async fn revoke_route_is_guarded_and_a_revoked_permit_is_refused_on_next_use() -> Result<()> {
    let root = temp_workspace("revoke")?;
    let (app, workspace) = app(&root)?;
    let created = send(
        &app,
        post("/agents", &format!("form_token={FORM}&name=local-coding"))?,
    )
    .await?;
    assert_eq!(location(&created)?, "/runs/new?done=agent");
    let spec_path = workspace.agent_dir("local-coding")?.join("agent.json");
    let mut spec_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&spec_path)?)?;
    spec_json["provider_policy"]["provider"] = serde_json::json!("mock");
    std::fs::write(&spec_path, serde_json::to_string_pretty(&spec_json)?)?;

    let started = send(
        &app,
        post(
            "/runs",
            &format!(
                "form_token={FORM}&agent=local-coding&task={}",
                enc("Apply a bounded patch to README.md")
            ),
        )?,
    )
    .await?;
    let run_url = location(&started)?;
    let run_dir = run_url
        .trim_start_matches("/runs/")
        .split('?')
        .next()
        .unwrap_or_default()
        .to_string();
    let run_dir = aidens_desktop::html::url_part(&run_dir);
    let _ = run_dir;
    let approvals = send(&app, get("/approvals")?).await?;
    let link = approvals
        .body
        .match_indices("href=\"/approvals/")
        .filter_map(|(index, _)| approvals.body[index + 6..].split('"').next())
        .find(|link| link.contains("/approvals/") && !link.ends_with("/decide"))
        .ok_or_else(|| anyhow!("no approval link"))?
        .to_string();
    let approved = send(
        &app,
        post(
            &format!("{link}/decide"),
            &format!("form_token={FORM}&choice=approve"),
        )?,
    )
    .await?;
    assert_eq!(location(&approved)?, format!("{link}?done=approved"));
    let decision = load_decisions(&workspace)?
        .decisions
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("no decision recorded"))?;
    let grant = decision
        .permit_grant
        .clone()
        .ok_or_else(|| anyhow!("approval without grant"))?;
    assert!(
        grant.expires_at.is_some(),
        "desktop permits must expire (D-G4)"
    );

    // Guard: revoke without the form token is refused.
    let no_token = send(&app, post(&format!("{link}/revoke"), "choice=revoke")?).await?;
    assert_eq!(no_token.status, StatusCode::FORBIDDEN);
    // Guard: cross-origin revoke is refused.
    let cross = Request::post(format!("{link}/revoke"))
        .header(header::HOST, HOST)
        .header(header::ORIGIN, "http://attacker.example")
        .header(header::COOKIE, format!("aidens_session={SESSION}"))
        .body(Body::from(format!("form_token={FORM}")))?;
    assert_eq!(send(&app, cross).await?.status, StatusCode::FORBIDDEN);
    assert!(
        load_revocations_count(&workspace)? == 0,
        "guarded calls must not revoke"
    );

    // Accepted revoke.
    let revoked = send(
        &app,
        post(&format!("{link}/revoke"), &format!("form_token={FORM}"))?,
    )
    .await?;
    assert_eq!(location(&revoked)?, format!("{link}?done=revoked"));
    assert_eq!(load_revocations_count(&workspace)?, 1);

    // A second revoke of the same permit is a typed conflict.
    let again = send(
        &app,
        post(&format!("{link}/revoke"), &format!("form_token={FORM}"))?,
    )
    .await?;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(load_revocations_count(&workspace)?, 1);

    // The revoked permit is refused on its next use.
    let next = send(
        &app,
        post(
            "/runs",
            &format!(
                "form_token={FORM}&agent=local-coding&task={}&permit={}",
                enc("Apply a bounded patch to README.md"),
                enc(decision.decision_id.as_str())
            ),
        )?,
    )
    .await?;
    let next_url = location(&next)?;
    let next_run = send(&app, get(&next_url)?).await?;
    assert!(
        !next_run.body.contains("outcome-succeeded"),
        "a revoked permit must not let the patch apply"
    );

    std::fs::remove_dir_all(&root)?;
    Ok(())
}

fn load_revocations_count(workspace: &DesktopWorkspaceV1) -> Result<usize> {
    Ok(aidens_desktop::approvals::load_revocations(workspace)?.len())
}

/// D-G5 atomic decide, through the HTTP surface: a second decision on a
/// request that is already decided is a 409 and adds no decision.
#[tokio::test]
async fn approval_replay_is_a_typed_conflict_and_adds_no_decision() -> Result<()> {
    let root = temp_workspace("replay")?;
    let (app, workspace) = app(&root)?;
    let created = send(
        &app,
        post("/agents", &format!("form_token={FORM}&name=local-coding"))?,
    )
    .await?;
    assert_eq!(location(&created)?, "/runs/new?done=agent");
    let spec_path = workspace.agent_dir("local-coding")?.join("agent.json");
    let mut spec_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&spec_path)?)?;
    spec_json["provider_policy"]["provider"] = serde_json::json!("mock");
    std::fs::write(&spec_path, serde_json::to_string_pretty(&spec_json)?)?;
    let started = send(
        &app,
        post(
            "/runs",
            &format!(
                "form_token={FORM}&agent=local-coding&task={}",
                enc("Apply a bounded patch to README.md")
            ),
        )?,
    )
    .await?;
    let run_url = location(&started)?;
    let _ = send(&app, get(&run_url)?).await?;
    let approvals = send(&app, get("/approvals")?).await?;
    let link = approvals
        .body
        .match_indices("href=\"/approvals/")
        .filter_map(|(index, _)| approvals.body[index + 6..].split('"').next())
        .find(|link| !link.ends_with("/decide"))
        .ok_or_else(|| anyhow!("no approval link"))?
        .to_string();
    let first = send(
        &app,
        post(
            &format!("{link}/decide"),
            &format!("form_token={FORM}&choice=approve"),
        )?,
    )
    .await?;
    assert_eq!(location(&first)?, format!("{link}?done=approved"));
    let second = send(
        &app,
        post(
            &format!("{link}/decide"),
            &format!("form_token={FORM}&choice=deny"),
        )?,
    )
    .await?;
    assert_eq!(second.status, StatusCode::CONFLICT);
    assert_eq!(load_decisions(&workspace)?.decisions.len(), 1);
    std::fs::remove_dir_all(&root)?;
    Ok(())
}
