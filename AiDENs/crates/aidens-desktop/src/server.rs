//! The local HTTP server that is the desktop app's window.
//!
//! Trust rules for anything that changes state (approve, deny, start a run,
//! create an agent, select a profile):
//! - the server listens on loopback unless told otherwise;
//! - every request needs the per-launch session token (first as `?token=`,
//!   then as an `HttpOnly; SameSite=Strict` cookie);
//! - the `Host` header must be one of the allowed hosts (stops DNS
//!   rebinding), and a cross-origin `Origin` on a post is refused;
//! - every post carries a second per-launch form token;
//! - pages run no scripts and the content security policy allows none.

use crate::approvals::{decide_and_record, revoke_and_record, DecisionErrorV1, OperatorChoiceV1};
use crate::html::{self, Frame, StartFormV1};
use crate::model::{self, ApprovalRowV1};
use crate::runs::{new_agent_from_template, start_run, RunRequestV1, RunRouteV1};
use crate::workspace::{
    list_agents, list_run_dirs, list_schedules, load_decisions, load_run, read_queue,
    DesktopWorkspaceV1, LoadedRunV1,
};
use aidens_app_kit::AiDENsProfile;
use anyhow::{anyhow, Result};
use axum::body::Body;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use chrono::Utc;
use std::sync::{Arc, Mutex};

const SESSION_COOKIE: &str = "aidens_session";
const STYLESHEET: &str = include_str!("../static/app.css");

/// Settings fixed for one launch.
#[derive(Debug, Clone)]
pub struct DesktopConfigV1 {
    pub workspace: DesktopWorkspaceV1,
    pub operator: String,
    /// `host[:port]` values the `Host` header may carry.
    pub allowed_hosts: Vec<String>,
    pub session_token: String,
    pub form_token: String,
    /// Provider and memory route for runs started from this desktop (D-G2/D-G3).
    /// Default is no Ollama route and no memory root: a `local` agent then
    /// abstains with a typed reason instead of silently mocking.
    pub run_route: RunRouteV1,
    /// TTL for permits approved from this desktop, in seconds (D-G4 default 900).
    pub permit_ttl_seconds: i64,
}

pub struct AppState {
    config: DesktopConfigV1,
    selected_profile: Mutex<AiDENsProfile>,
}

impl AppState {
    fn selected_profile(&self) -> AiDENsProfile {
        match self.selected_profile.lock() {
            Ok(guard) => *guard,
            Err(poisoned) => *poisoned.into_inner(),
        }
    }

    fn select_profile(&self, profile: AiDENsProfile) {
        match self.selected_profile.lock() {
            Ok(mut guard) => *guard = profile,
            Err(poisoned) => *poisoned.into_inner() = profile,
        }
    }
}

/// A fresh random token (32 bytes, hex) from the operating system.
pub fn random_token() -> Result<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| anyhow!("no OS randomness: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

pub fn router(config: DesktopConfigV1) -> Router {
    let state = Arc::new(AppState {
        config,
        selected_profile: Mutex::new(AiDENsProfile::CodingAgent),
    });
    Router::new()
        .route("/", get(overview))
        .route("/runs", get(runs_page).post(start_run_post))
        .route("/runs/new", get(start_page))
        .route("/runs/{run}", get(run_page))
        .route("/approvals", get(approvals_page))
        .route("/approvals/{run}/{request}", get(approval_page))
        .route("/approvals/{run}/{request}/decide", post(decide_post))
        .route("/approvals/{run}/{request}/revoke", post(revoke_post))
        .route("/queue", get(queue_page))
        .route("/profiles", get(profiles_page))
        .route("/profiles/select", post(select_profile_post))
        .route("/agents", post(new_agent_post))
        .route("/static/app.css", get(stylesheet))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0_u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn header_str(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn session_cookie(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == SESSION_COOKIE)
        .map(|(_, value)| value.to_string())
}

/// Decode an `application/x-www-form-urlencoded` string into pairs, keeping
/// repeated keys.
pub fn parse_form(input: &str) -> Vec<(String, String)> {
    input
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(key), percent_decode(value))
        })
        .collect()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3])
                    .ok()
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok());
                match hex {
                    Some(byte) => {
                        out.push(byte);
                        index += 3;
                    }
                    None => {
                        out.push(b'%');
                        index += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn first<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

fn all(pairs: &[(String, String)], key: &str) -> Vec<String> {
    pairs
        .iter()
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.clone())
        .collect()
}

fn plain(status: StatusCode, text: &str) -> Response {
    (status, text.to_string()).into_response()
}

fn secure_headers(response: &mut Response) {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'self'; img-src 'self'; form-action 'self'; \
             frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

async fn guard(State(state): State<Arc<AppState>>, request: Request, next: Next) -> Response {
    let config = &state.config;
    let headers = request.headers();
    let host = header_str(headers, header::HOST).unwrap_or("");
    if !config
        .allowed_hosts
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(host))
    {
        let mut response = plain(StatusCode::MISDIRECTED_REQUEST, "unexpected Host header");
        secure_headers(&mut response);
        return response;
    }
    if request.method() == Method::POST {
        if let Some(origin) = header_str(headers, header::ORIGIN) {
            let same = origin
                .strip_prefix("http://")
                .or_else(|| origin.strip_prefix("https://"))
                .is_some_and(|origin_host| origin_host.eq_ignore_ascii_case(host));
            if !same {
                let mut response = plain(StatusCode::FORBIDDEN, "cross-origin post refused");
                secure_headers(&mut response);
                return response;
            }
        }
    }
    let cookie_ok = session_cookie(headers)
        .is_some_and(|value| constant_time_eq(&value, &config.session_token));
    if !cookie_ok {
        let query = request.uri().query().unwrap_or("");
        let pairs = parse_form(query);
        let token_ok = first(&pairs, "token")
            .is_some_and(|token| constant_time_eq(token, &config.session_token));
        let mut response = if token_ok && request.method() == Method::GET {
            let path = request.uri().path().to_string();
            let mut response = Response::new(Body::empty());
            *response.status_mut() = StatusCode::SEE_OTHER;
            if let Ok(location) = HeaderValue::from_str(&path) {
                response.headers_mut().insert(header::LOCATION, location);
            }
            if let Ok(cookie) = HeaderValue::from_str(&format!(
                "{SESSION_COOKIE}={}; HttpOnly; SameSite=Strict; Path=/",
                config.session_token
            )) {
                response.headers_mut().insert(header::SET_COOKIE, cookie);
            }
            response
        } else {
            plain(
                StatusCode::UNAUTHORIZED,
                "Open the address aidens-desktop printed when it started (it carries this session's token).",
            )
        };
        secure_headers(&mut response);
        return response;
    }
    let mut response = next.run(request).await;
    secure_headers(&mut response);
    response
}

/// The refusal to send when a post lacks the session's form token.
fn check_form_token(state: &AppState, pairs: &[(String, String)]) -> Option<Response> {
    let ok = first(pairs, "form_token")
        .is_some_and(|token| constant_time_eq(token, &state.config.form_token));
    (!ok).then(|| plain(StatusCode::FORBIDDEN, "missing or wrong form token"))
}

fn redirect(location: &str) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::SEE_OTHER;
    if let Ok(value) = HeaderValue::from_str(location) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response
}

fn html_response(status: StatusCode, body: String) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
        .into_response()
}

/// Fixed notices selected by code, so no request text is echoed back.
fn notice_for(query: Option<&str>) -> Option<&'static str> {
    let pairs = parse_form(query.unwrap_or(""));
    match first(&pairs, "done")? {
        "approved" => Some("Approved. The permit is recorded in the workspace decision log."),
        "denied" => Some("Denied. The decision is recorded in the workspace decision log."),
        "started" => Some("Run finished. Its run directory, bundle and receipts are below."),
        "profile" => Some("Profile selected."),
        "agent" => Some("Agent created from the local-coding template."),
        _ => None,
    }
}

/// Everything most screens need, read fresh on each request.
struct Snapshot {
    runs: Vec<LoadedRunV1>,
    decisions: Vec<aidens_contracts::ApprovalDecisionV1>,
    decision_log_problems: Vec<String>,
}

fn snapshot(workspace: &DesktopWorkspaceV1) -> Result<Snapshot> {
    let mut runs = Vec::new();
    for name in list_run_dirs(workspace)? {
        runs.push(load_run(workspace, &name)?);
    }
    let log = load_decisions(workspace)?;
    let mut decision_log_problems = log.unreadable;
    if !log.chain_verified {
        decision_log_problems.insert(0, "the approval decision log failed its chain check".into());
    }
    Ok(Snapshot {
        runs,
        decisions: log.decisions,
        decision_log_problems,
    })
}

struct Rendered {
    title: String,
    active: &'static str,
    body: String,
    refresh_seconds: Option<u32>,
}

fn render(
    state: &AppState,
    snap: Option<&Snapshot>,
    notice: Option<&str>,
    rendered: Rendered,
) -> Response {
    let pending = snap.map_or(0, |snap| {
        model::pending_approvals(&snap.runs, &snap.decisions).len()
    });
    let mut body = String::new();
    if let Some(snap) = snap {
        for problem in &snap.decision_log_problems {
            body.push_str(&html::error_page(problem));
        }
    }
    body.push_str(&rendered.body);
    let workspace = state.config.workspace.root.display().to_string();
    let page = html::page(
        &Frame {
            title: &rendered.title,
            active: rendered.active,
            workspace: &workspace,
            pending_approvals: pending,
            operator: &state.config.operator,
            notice,
            refresh_seconds: rendered.refresh_seconds,
        },
        &body,
    );
    html_response(StatusCode::OK, page)
}

fn failure(state: &AppState, error: &anyhow::Error) -> Response {
    let workspace = state.config.workspace.root.display().to_string();
    let page = html::page(
        &Frame {
            title: "Something went wrong",
            active: "",
            workspace: &workspace,
            pending_approvals: 0,
            operator: &state.config.operator,
            notice: None,
            refresh_seconds: None,
        },
        &html::error_page(&format!("{error:#}")),
    );
    html_response(StatusCode::INTERNAL_SERVER_ERROR, page)
}

async fn stylesheet() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLESHEET,
    )
        .into_response()
}

async fn overview(State(state): State<Arc<AppState>>, RawQuery(query): RawQuery) -> Response {
    let workspace = &state.config.workspace;
    let result = (|| -> Result<Response> {
        let snap = snapshot(workspace)?;
        let rows = snap
            .runs
            .iter()
            .map(|run| model::run_row(run, &snap.decisions))
            .collect::<Vec<_>>();
        let pending = model::pending_approvals(&snap.runs, &snap.decisions);
        let queue = model::queue_view(
            &workspace.queue.root,
            &workspace.queue.name,
            &read_queue(workspace),
            &list_schedules(workspace)?,
            Utc::now(),
        );
        let body = html::overview(&rows, &pending, &queue, state.selected_profile().id());
        Ok(render(
            &state,
            Some(&snap),
            notice_for(query.as_deref()),
            Rendered {
                title: "Overview".into(),
                active: "overview",
                body,
                refresh_seconds: Some(15),
            },
        ))
    })();
    result.unwrap_or_else(|error| failure(&state, &error))
}

async fn runs_page(State(state): State<Arc<AppState>>) -> Response {
    let result = (|| -> Result<Response> {
        let snap = snapshot(&state.config.workspace)?;
        let rows = snap
            .runs
            .iter()
            .map(|run| model::run_row(run, &snap.decisions))
            .collect::<Vec<_>>();
        let body = html::run_table(&rows);
        Ok(render(
            &state,
            Some(&snap),
            None,
            Rendered {
                title: "Runs".into(),
                active: "runs",
                body,
                refresh_seconds: Some(15),
            },
        ))
    })();
    result.unwrap_or_else(|error| failure(&state, &error))
}

async fn run_page(
    State(state): State<Arc<AppState>>,
    Path(run): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let result = (|| -> Result<Response> {
        let snap = snapshot(&state.config.workspace)?;
        let loaded = snap
            .runs
            .iter()
            .find(|loaded| loaded.dir_name == run)
            .ok_or_else(|| anyhow!("no run named {run}"))?;
        let detail = model::run_detail(loaded, &snap.decisions);
        Ok(render(
            &state,
            Some(&snap),
            notice_for(query.as_deref()),
            Rendered {
                title: format!("Run {run}"),
                active: "runs",
                body: html::run_detail(&detail),
                refresh_seconds: None,
            },
        ))
    })();
    result.unwrap_or_else(|error| failure(&state, &error))
}

async fn approvals_page(State(state): State<Arc<AppState>>, RawQuery(query): RawQuery) -> Response {
    let result = (|| -> Result<Response> {
        let snap = snapshot(&state.config.workspace)?;
        let pending = model::pending_approvals(&snap.runs, &snap.decisions);
        let decided = snap
            .runs
            .iter()
            .flat_map(|run| model::approval_rows(run, &snap.decisions))
            .filter(|row| row.status != crate::approvals::ApprovalStatusV1::Pending)
            .collect::<Vec<ApprovalRowV1>>();
        let mut body = String::from("<h2>Pending</h2>");
        body.push_str(&html::approval_table(&pending, true));
        body.push_str("<h2>Decided</h2>");
        body.push_str(&html::approval_table(&decided, true));
        Ok(render(
            &state,
            Some(&snap),
            notice_for(query.as_deref()),
            Rendered {
                title: "Approvals".into(),
                active: "approvals",
                body,
                refresh_seconds: Some(15),
            },
        ))
    })();
    result.unwrap_or_else(|error| failure(&state, &error))
}

async fn approval_page(
    State(state): State<Arc<AppState>>,
    Path((run, request)): Path<(String, String)>,
    RawQuery(query): RawQuery,
) -> Response {
    let result = (|| -> Result<Response> {
        let snap = snapshot(&state.config.workspace)?;
        let loaded = snap
            .runs
            .iter()
            .find(|loaded| loaded.dir_name == run)
            .ok_or_else(|| anyhow!("no run named {run}"))?;
        let row = model::approval_rows(loaded, &snap.decisions)
            .into_iter()
            .find(|row| row.request.request_id.as_str() == request)
            .ok_or_else(|| anyhow!("no approval request {request} in run {run}"))?;
        let body = html::approval_review(
            &row,
            &state.config.form_token,
            &state.config.operator,
            state.config.permit_ttl_seconds,
        );
        Ok(render(
            &state,
            Some(&snap),
            notice_for(query.as_deref()),
            Rendered {
                title: format!("Approval request: {}", row.request.tool_id),
                active: "approvals",
                body,
                refresh_seconds: None,
            },
        ))
    })();
    result.unwrap_or_else(|error| failure(&state, &error))
}

async fn decide_post(
    State(state): State<Arc<AppState>>,
    Path((run, request)): Path<(String, String)>,
    body: String,
) -> Response {
    let pairs = parse_form(&body);
    if let Some(response) = check_form_token(&state, &pairs) {
        return response;
    }
    let choice = match first(&pairs, "choice") {
        Some("approve") => OperatorChoiceV1::Approve,
        Some("deny") => OperatorChoiceV1::Deny,
        _ => return plain(StatusCode::BAD_REQUEST, "choice must be approve or deny"),
    };
    match decide_and_record(
        &state.config.workspace,
        &run,
        &request,
        choice,
        &state.config.operator,
        state.config.permit_ttl_seconds,
    ) {
        Ok(_) => redirect(&format!(
            "/approvals/{}/{}?done={}",
            html::url_part(&run),
            html::url_part(&request),
            match choice {
                OperatorChoiceV1::Approve => "approved",
                OperatorChoiceV1::Deny => "denied",
            }
        )),
        Err(error) => decision_failure(&state, &error),
    }
}

/// Typed mapping: an already-decided request is a 409 Conflict, not a 500.
fn decision_failure(state: &AppState, error: &DecisionErrorV1) -> Response {
    match error {
        DecisionErrorV1::AlreadyDecided { .. }
        | DecisionErrorV1::AlreadyRevoked { .. }
        | DecisionErrorV1::NotApproved { .. } => {
            let message = error.to_string();
            let workspace = state.config.workspace.root.display().to_string();
            let page = html::page(
                &Frame {
                    title: "Conflict",
                    active: "",
                    workspace: &workspace,
                    pending_approvals: 0,
                    operator: &state.config.operator,
                    notice: None,
                    refresh_seconds: None,
                },
                &html::error_page(&message),
            );
            html_response(StatusCode::CONFLICT, page)
        }
        DecisionErrorV1::NotFound(_) => failure(state, &anyhow::anyhow!("{error}")),
        DecisionErrorV1::Invalid(_) => plain(StatusCode::BAD_REQUEST, &error.to_string()),
        DecisionErrorV1::Store(inner) => failure(state, inner),
    }
}

async fn revoke_post(
    State(state): State<Arc<AppState>>,
    Path((run, request)): Path<(String, String)>,
    body: String,
) -> Response {
    let pairs = parse_form(&body);
    if let Some(response) = check_form_token(&state, &pairs) {
        return response;
    }
    match revoke_and_record(
        &state.config.workspace,
        &run,
        &request,
        &state.config.operator,
    ) {
        Ok(_) => redirect(&format!(
            "/approvals/{}/{}?done=revoked",
            html::url_part(&run),
            html::url_part(&request)
        )),
        Err(error) => decision_failure(&state, &error),
    }
}

async fn queue_page(State(state): State<Arc<AppState>>) -> Response {
    let workspace = &state.config.workspace;
    let result = (|| -> Result<Response> {
        let view = model::queue_view(
            &workspace.queue.root,
            &workspace.queue.name,
            &read_queue(workspace),
            &list_schedules(workspace)?,
            Utc::now(),
        );
        let snap = snapshot(workspace)?;
        Ok(render(
            &state,
            Some(&snap),
            None,
            Rendered {
                title: "Queue & schedules".into(),
                active: "queue",
                body: html::queue(&view),
                refresh_seconds: Some(10),
            },
        ))
    })();
    result.unwrap_or_else(|error| failure(&state, &error))
}

async fn profiles_page(State(state): State<Arc<AppState>>, RawQuery(query): RawQuery) -> Response {
    let result = (|| -> Result<Response> {
        let snap = snapshot(&state.config.workspace)?;
        let rows = model::profile_rows(state.selected_profile());
        Ok(render(
            &state,
            Some(&snap),
            notice_for(query.as_deref()),
            Rendered {
                title: "Profiles".into(),
                active: "profiles",
                body: html::profiles(&rows, &state.config.form_token),
                refresh_seconds: None,
            },
        ))
    })();
    result.unwrap_or_else(|error| failure(&state, &error))
}

async fn select_profile_post(State(state): State<Arc<AppState>>, body: String) -> Response {
    let pairs = parse_form(&body);
    if let Some(response) = check_form_token(&state, &pairs) {
        return response;
    }
    match first(&pairs, "profile").and_then(AiDENsProfile::from_id) {
        Some(profile) => {
            state.select_profile(profile);
            redirect("/profiles?done=profile")
        }
        None => plain(StatusCode::BAD_REQUEST, "unknown profile"),
    }
}

async fn start_page(State(state): State<Arc<AppState>>, RawQuery(query): RawQuery) -> Response {
    let workspace = &state.config.workspace;
    let result = (|| -> Result<Response> {
        let pairs = parse_form(query.as_deref().unwrap_or(""));
        let snap = snapshot(workspace)?;
        let selected = state.selected_profile();
        let agents = model::agent_options(&list_agents(workspace)?, selected);
        let permits = model::permit_options(&snap.decisions);
        let from_run = first(&pairs, "from_run")
            .map(|name| load_run(workspace, name))
            .transpose()?;
        let preset_task = from_run.as_ref().and_then(|run| run.task_text.clone());
        let preset_agent = first(&pairs, "agent")
            .map(str::to_string)
            .or_else(|| from_run.as_ref().and_then(|run| agent_of_run(run, &agents)));
        let preset_permits = all(&pairs, "permit");
        let body = html::start_form(&StartFormV1 {
            agents: &agents,
            permits: &permits,
            selected_profile: selected.id(),
            route_summary: &route_summary(&state.config.run_route),
            preset_agent: preset_agent.as_deref(),
            preset_task: preset_task.as_deref(),
            preset_permits: &preset_permits,
            form_token: &state.config.form_token,
        });
        Ok(render(
            &state,
            Some(&snap),
            notice_for(query.as_deref()),
            Rendered {
                title: "Start a run".into(),
                active: "start",
                body,
                refresh_seconds: None,
            },
        ))
    })();
    result.unwrap_or_else(|error| failure(&state, &error))
}

/// Human-readable route for the start page. Names exactly what is configured;
/// with no route it says so, rather than claiming a provider.
fn route_summary(route: &RunRouteV1) -> String {
    let provider = match &route.ollama {
        Some(ollama) => format!(
            "local Ollama, model {} at {}",
            ollama.model, ollama.base_url
        ),
        None => "no provider route configured (a local agent abstains; no mock)".to_string(),
    };
    match &route.memory_store_root {
        Some(root) => format!("{provider}; durable memory root {root}"),
        None => format!("{provider}; no durable memory root configured"),
    }
}

/// The agent a run came from, matched by its sandbox root under `agents/`.
fn agent_of_run(run: &LoadedRunV1, agents: &[model::AgentOptionV1]) -> Option<String> {
    let report = run.report.as_ref().ok()?;
    let sandbox = report
        .approval_requests
        .first()
        .map(|request| request.sandbox_root.clone())?;
    agents
        .iter()
        .find(|agent| sandbox.contains(&format!("/agents/{}/", agent.dir_name)))
        .map(|agent| agent.dir_name.clone())
}

async fn start_run_post(State(state): State<Arc<AppState>>, body: String) -> Response {
    let pairs = parse_form(&body);
    if let Some(response) = check_form_token(&state, &pairs) {
        return response;
    }
    let request = RunRequestV1 {
        agent_dir_name: first(&pairs, "agent").unwrap_or("").to_string(),
        task: first(&pairs, "task").unwrap_or("").to_string(),
        permit_decision_ids: all(&pairs, "permit"),
    };
    match start_run(
        state.config.workspace.clone(),
        request,
        state.config.run_route.clone(),
    )
    .await
    {
        Ok(started) => redirect(&format!(
            "/runs/{}?done=started",
            html::url_part(&started.run_dir_name)
        )),
        Err(error) => failure(&state, &error),
    }
}

async fn new_agent_post(State(state): State<Arc<AppState>>, body: String) -> Response {
    let pairs = parse_form(&body);
    if let Some(response) = check_form_token(&state, &pairs) {
        return response;
    }
    let name = first(&pairs, "name").unwrap_or("").to_string();
    match new_agent_from_template(&state.config.workspace, &name) {
        Ok(_) => redirect("/runs/new?done=agent"),
        Err(error) => failure(&state, &error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_decoding_keeps_repeats_and_decodes_escapes() {
        let pairs = parse_form("permit=a%3Ab&permit=c&task=apply+the%20patch&x");
        assert_eq!(
            all(&pairs, "permit"),
            vec!["a:b".to_string(), "c".to_string()]
        );
        assert_eq!(first(&pairs, "task"), Some("apply the patch"));
        assert_eq!(first(&pairs, "x"), Some(""));
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
    }

    #[test]
    fn token_comparison_is_exact() {
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"));
    }
}
