//! HTML for each screen, built from the view models. No scripts: every
//! action is a plain form post, and every value is escaped.

use crate::approvals::ApprovalStatusV1;
use crate::model::{
    AgentOptionV1, ApprovalRowV1, PermitOptionV1, ProfileRowV1, QueueStateViewV1, QueueViewV1,
    RunDetailV1, RunRowV1,
};
use chrono::{DateTime, Utc};
use std::fmt::Write as _;

/// Escape text for HTML element content and quoted attribute values.
pub fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Percent-encode one URL path segment or query value.
pub fn url_part(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn time(at: &DateTime<Utc>) -> String {
    at.format("%Y-%m-%d %H:%M:%S UTC").to_string()
}

fn check_mark(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "<span class=\"ok\">verified</span>",
        Some(false) => "<span class=\"bad\">FAILED</span>",
        None => "<span class=\"muted\">none</span>",
    }
}

/// Shared frame for every screen.
pub struct Frame<'a> {
    pub title: &'a str,
    pub active: &'a str,
    pub workspace: &'a str,
    pub pending_approvals: usize,
    pub operator: &'a str,
    pub notice: Option<&'a str>,
    pub refresh_seconds: Option<u32>,
}

pub fn page(frame: &Frame<'_>, body: &str) -> String {
    let nav = [
        ("overview", "/", "Overview".to_string()),
        ("runs", "/runs", "Runs".to_string()),
        (
            "approvals",
            "/approvals",
            if frame.pending_approvals > 0 {
                format!("Approvals ({})", frame.pending_approvals)
            } else {
                "Approvals".to_string()
            },
        ),
        ("queue", "/queue", "Queue &amp; schedules".to_string()),
        ("profiles", "/profiles", "Profiles".to_string()),
        ("start", "/runs/new", "Start a run".to_string()),
    ]
    .iter()
    .map(|(key, href, label)| {
        format!(
            "<a href=\"{href}\"{}>{label}</a>",
            if *key == frame.active {
                " class=\"active\""
            } else {
                ""
            }
        )
    })
    .collect::<String>();
    let refresh = frame
        .refresh_seconds
        .map(|seconds| format!("<meta http-equiv=\"refresh\" content=\"{seconds}\">"))
        .unwrap_or_default();
    let notice = frame
        .notice
        .map(|text| format!("<p class=\"notice\">{}</p>", esc(text)))
        .unwrap_or_default();
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">{refresh}\
<title>{title} · AiDENs</title><link rel=\"stylesheet\" href=\"/static/app.css\"></head>\
<body><header><strong>AiDENs</strong><nav>{nav}</nav>\
<span class=\"who\">operator: {operator} · workspace: {workspace}</span></header>\
<main><h1>{title}</h1>{notice}{body}</main></body></html>\n",
        title = esc(frame.title),
        operator = esc(frame.operator),
        workspace = esc(frame.workspace),
    )
}

pub fn overview(
    runs: &[RunRowV1],
    pending: &[ApprovalRowV1],
    queue: &QueueViewV1,
    selected_profile: &str,
) -> String {
    let mut body = String::new();
    let queue_line = match &queue.state {
        QueueStateViewV1::Ready {
            state_counts,
            safe_mode_enabled,
            ..
        } => {
            let counts = state_counts
                .iter()
                .map(|(state, count)| format!("{count} {}", esc(state)))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{}{}",
                if counts.is_empty() {
                    "empty".to_string()
                } else {
                    counts
                },
                if *safe_mode_enabled {
                    " · <span class=\"bad\">safe mode on</span>"
                } else {
                    ""
                }
            )
        }
        QueueStateViewV1::NotCreated { .. } => "no queue in this workspace yet".to_string(),
        QueueStateViewV1::Failed(error) => format!("<span class=\"bad\">{}</span>", esc(error)),
    };
    let _ = write!(
        body,
        "<div class=\"cards\">\
<a class=\"card{}\" href=\"/approvals\"><b>{}</b> pending approvals</a>\
<a class=\"card\" href=\"/runs\"><b>{}</b> runs</a>\
<a class=\"card\" href=\"/queue\">queue: {}<br>{} schedules</a>\
<a class=\"card\" href=\"/profiles\">profile: <b>{}</b></a></div>",
        if pending.is_empty() { "" } else { " attention" },
        pending.len(),
        runs.len(),
        queue_line,
        queue.schedules.len(),
        esc(selected_profile),
    );
    if !pending.is_empty() {
        body.push_str("<h2>Waiting for you</h2>");
        body.push_str(&approval_table(pending, true));
    }
    body.push_str("<h2>Latest runs</h2>");
    let latest = runs.iter().take(5).cloned().collect::<Vec<_>>();
    body.push_str(&run_table(&latest));
    body
}

pub fn run_table(runs: &[RunRowV1]) -> String {
    if runs.is_empty() {
        return "<p class=\"muted\">No runs yet. <a href=\"/runs/new\">Start one</a>.</p>"
            .to_string();
    }
    let mut out = String::from(
        "<div class=\"scroll\"><table><tr><th>Run</th><th>Started</th><th>Profile</th><th>Outcome</th>\
<th>Approvals</th><th>Receipt chain</th><th>Bundle digest</th></tr>",
    );
    for run in runs {
        let _ = write!(
            out,
            "<tr><td><a href=\"/runs/{href}\">{dir}</a>{errors}</td><td>{started}</td><td>{profile}</td>\
<td class=\"outcome-{outcome}\">{outcome} <span class=\"muted\">{class}</span></td><td>{approvals}</td><td>{chain}</td><td>{bundle}</td></tr>",
            href = url_part(&run.dir_name),
            dir = esc(&run.dir_name),
            errors = if run.read_errors.is_empty() {
                String::new()
            } else {
                format!(" <span class=\"bad\">({} read errors)</span>", run.read_errors.len())
            },
            started = run.started_at.as_ref().map(time).unwrap_or_default(),
            profile = esc(&run.profile),
            outcome = esc(&run.outcome),
            class = esc(&run.failure_class),
            approvals = if run.pending_approvals > 0 {
                format!(
                    "<b class=\"bad\">{} pending</b> of {}",
                    run.pending_approvals, run.approval_requests
                )
            } else {
                format!("{} requested", run.approval_requests)
            },
            chain = check_mark(run.receipt_chain_verified),
            bundle = check_mark(run.bundle_digest_verified),
        );
    }
    out.push_str("</table></div>");
    out
}

fn status_cell(status: &ApprovalStatusV1) -> String {
    match status {
        ApprovalStatusV1::Pending => "<b class=\"bad\">pending</b>".to_string(),
        ApprovalStatusV1::Approved {
            decision_id,
            permit_id,
            decided_by,
        } => format!(
            "<span class=\"ok\">approved</span> by {} <span class=\"id\">{}</span> \
<span class=\"id\">{}</span>",
            esc(decided_by),
            esc(decision_id.as_str()),
            esc(permit_id.as_str())
        ),
        ApprovalStatusV1::Denied {
            decision_id,
            decided_by,
        } => format!(
            "denied by {} <span class=\"id\">{}</span>",
            esc(decided_by),
            esc(decision_id.as_str())
        ),
    }
}

pub fn approval_table(rows: &[ApprovalRowV1], with_run: bool) -> String {
    if rows.is_empty() {
        return "<p class=\"muted\">No approval requests.</p>".to_string();
    }
    let mut out = String::from("<div class=\"scroll\"><table><tr>");
    if with_run {
        out.push_str("<th>Run</th>");
    }
    out.push_str("<th>Tool</th><th>Risk</th><th>Sandbox</th><th>Status</th><th></th></tr>");
    for row in rows {
        out.push_str("<tr>");
        if with_run {
            let _ = write!(
                out,
                "<td><a href=\"/runs/{}\">{}</a></td>",
                url_part(&row.run_dir_name),
                esc(&row.run_dir_name)
            );
        }
        let _ = write!(
            out,
            "<td>{tool}</td><td class=\"risk\">{risk}</td><td class=\"path\">{sandbox}</td><td>{status}</td>\
<td><a href=\"/approvals/{run}/{request}\">{action}</a></td></tr>",
            tool = esc(&row.request.tool_id),
            risk = esc(&row.request.risk_class.to_string()),
            sandbox = esc(&row.request.sandbox_root),
            status = status_cell(&row.status),
            run = url_part(&row.run_dir_name),
            request = url_part(row.request.request_id.as_str()),
            action = if row.status == ApprovalStatusV1::Pending {
                "Review"
            } else {
                "Details"
            },
        );
    }
    out.push_str("</table></div>");
    out
}

/// The review screen. Approve and deny are separate forms that post only the
/// run, the request ID and the session's form token; the server reads the
/// request again from the run before deciding. An approved permit shows its
/// expiry and a revoke form (D-G4/D-G5).
pub fn approval_review(
    row: &ApprovalRowV1,
    form_token: &str,
    operator: &str,
    permit_ttl_seconds: i64,
) -> String {
    let request = &row.request;
    let mut out = String::new();
    let _ = write!(
        out,
        "<dl class=\"facts\">\
<dt>Tool</dt><dd>{tool}</dd><dt>Risk class</dt><dd class=\"risk\">{risk}</dd>\
<dt>Sandbox root</dt><dd class=\"path\">{sandbox}</dd><dt>Scope</dt><dd class=\"path\">{scope}</dd>\
<dt>Reason</dt><dd>{reason}</dd><dt>Reason codes</dt><dd>{codes}</dd>\
<dt>Requested</dt><dd>{requested}</dd><dt>Run</dt><dd><a href=\"/runs/{run_href}\">{run}</a></dd>\
<dt>Request ID</dt><dd class=\"id\">{request_id}</dd><dt>Status</dt><dd>{status}</dd></dl>",
        tool = esc(&request.tool_id),
        risk = esc(&request.risk_class.to_string()),
        sandbox = esc(&request.sandbox_root),
        scope = esc(&request.scope),
        reason = esc(&request.reason),
        codes = esc(&request.reason_codes.join(", ")),
        requested = time(&request.requested_at),
        run_href = url_part(&row.run_dir_name),
        run = esc(&row.run_dir_name),
        request_id = esc(request.request_id.as_str()),
        status = status_cell(&row.status),
    );
    if row.status == ApprovalStatusV1::Pending {
        let action = format!(
            "/approvals/{}/{}/decide",
            url_part(&row.run_dir_name),
            url_part(request.request_id.as_str())
        );
        let _ = write!(
            out,
            "<p>Approving records a permit for <b>{tool}</b> only, inside <b class=\"path\">{sandbox}</b>, \
granted by <b>{operator}</b>. It does not re-run anything by itself: a later run uses it only when \
you attach it on the start form.</p>\
<div class=\"decide\">\
<form method=\"post\" action=\"{action}\"><input type=\"hidden\" name=\"form_token\" value=\"{token}\">\
<input type=\"hidden\" name=\"choice\" value=\"approve\"><button class=\"approve\">Approve this permit</button></form>\
<form method=\"post\" action=\"{action}\"><input type=\"hidden\" name=\"form_token\" value=\"{token}\">\
<input type=\"hidden\" name=\"choice\" value=\"deny\"><button class=\"deny\">Deny</button></form></div>",
            tool = esc(&request.tool_id),
            sandbox = esc(&request.sandbox_root),
            operator = esc(operator),
            action = esc(&action),
            token = esc(form_token),
        );
    } else if let ApprovalStatusV1::Approved { decision_id, .. } = &row.status {
        let _ = write!(
            out,
            "<p class=\"muted\">Permit expiry: the grant is valid until its declared expiry \
({ttl} s after approval by default) or until revoked. Revoke is append-only and takes effect on \
the permit's next use.</p>\
<div class=\"decide\"><form method=\"post\" action=\"/approvals/{run}/{request}/revoke\">\
<input type=\"hidden\" name=\"form_token\" value=\"{token}\"><button class=\"deny\">Revoke this permit</button></form></div>\
<p><a class=\"button\" href=\"/runs/new?from_run={}&amp;permit={}\">Start a run with this permit</a></p>",
            url_part(&row.run_dir_name),
            url_part(decision_id.as_str()),
            ttl = permit_ttl_seconds,
            run = url_part(&row.run_dir_name),
            request = url_part(request.request_id.as_str()),
            token = esc(form_token),
        );
    }
    out
}

pub fn run_detail(detail: &RunDetailV1) -> String {
    let row = &detail.row;
    let mut out = String::new();
    let _ = write!(
        out,
        "<dl class=\"facts\"><dt>Run ID</dt><dd class=\"id\">{run_id}</dd><dt>Profile</dt><dd>{profile}</dd>\
<dt>Outcome</dt><dd class=\"outcome-{outcome}\">{outcome} <span class=\"muted\">{class}</span></dd>\
<dt>Failure reason codes</dt><dd>{codes}</dd><dt>Support tier</dt><dd>{tier}</dd>\
<dt>Receipt chain</dt><dd>{chain}</dd><dt>Run bundle digest</dt><dd>{bundle} <span class=\"id\">{digest}</span></dd>\
<dt>Replay</dt><dd class=\"path\">{replay}</dd></dl>",
        run_id = esc(&row.run_id),
        profile = esc(&row.profile),
        outcome = esc(&row.outcome),
        class = esc(&row.failure_class),
        codes = esc(&detail.failure_reason_codes.join(", ")),
        tier = esc(detail.support_tier.as_deref().unwrap_or("")),
        chain = check_mark(row.receipt_chain_verified),
        bundle = check_mark(row.bundle_digest_verified),
        digest = esc(detail.bundle_content_digest.as_deref().unwrap_or("")),
        replay = esc(detail.replay_link.as_deref().unwrap_or("")),
    );
    for error in &row.read_errors {
        let _ = write!(out, "<p class=\"bad\">{}</p>", esc(error));
    }
    if let Some(task) = &detail.task_text {
        let _ = write!(out, "<h2>Task</h2><pre>{}</pre>", esc(task));
    }
    if let Some(text) = &detail.final_text {
        let _ = write!(out, "<h2>Final output</h2><pre>{}</pre>", esc(text));
    }
    let _ = write!(
        out,
        "<p><a class=\"button\" href=\"/runs/new?from_run={}\">Run this task again</a></p>",
        url_part(&row.dir_name)
    );
    out.push_str("<h2>Memory</h2>");
    if detail.memory_grounding.is_empty() {
        out.push_str("<p class=\"muted\">No memory grounding receipts for this run.</p>");
    } else {
        out.push_str("<ul>");
        for receipt in &detail.memory_grounding {
            let _ = write!(out, "<li class=\"id\">{}</li>", esc(receipt));
        }
        out.push_str("</ul>");
    }
    out.push_str("<h2>Approval requests</h2>");
    out.push_str(&approval_table(&detail.approvals, false));
    out.push_str("<h2>Tool invocations</h2>");
    if detail.tools.is_empty() {
        out.push_str("<p class=\"muted\">None.</p>");
    } else {
        out.push_str("<div class=\"scroll\"><table><tr><th>Tool</th><th>Outcome</th><th>Permit</th><th>Reason codes</th><th>Receipt</th></tr>");
        for tool in &detail.tools {
            let _ = write!(
                out,
                "<tr><td>{}</td><td class=\"{}\">{}</td><td class=\"id\">{}</td><td>{}</td><td class=\"id\">{}</td></tr>",
                esc(&tool.tool_id),
                if tool.succeeded { "ok" } else { "bad" },
                esc(&tool.outcome),
                esc(tool.permit_grant_id.as_deref().unwrap_or("")),
                esc(&tool.reason_codes.join(", ")),
                esc(&tool.receipt_id),
            );
        }
        out.push_str("</table></div>");
    }
    if !detail.permit_uses.is_empty() {
        out.push_str("<h2>Permit use</h2><div class=\"scroll\"><table><tr><th>Tool</th><th>Allowed</th><th>Permit</th><th>Receipt</th></tr>");
        for usage in &detail.permit_uses {
            let _ = write!(
                out,
                "<tr><td>{}</td><td>{}</td><td class=\"id\">{}</td><td class=\"id\">{}</td></tr>",
                esc(&usage.tool_id),
                if usage.allowed { "yes" } else { "no" },
                esc(&usage.permit_id),
                esc(&usage.receipt_id),
            );
        }
        out.push_str("</table></div>");
    }
    out.push_str("<h2>Canonical receipts</h2>");
    if detail.receipts.is_empty() {
        out.push_str("<p class=\"muted\">None.</p>");
    } else {
        out.push_str("<div class=\"scroll\"><table><tr><th>#</th><th>Owner</th><th>Schema</th><th>Receipt</th><th>Content digest</th><th>Recorded</th></tr>");
        for receipt in &detail.receipts {
            let _ = write!(
                out,
                "<tr><td>{}</td><td>{}</td><td>{}</td><td class=\"id\">{}</td><td>{} <span class=\"id\">{}</span></td><td>{}</td></tr>",
                receipt.sequence_number,
                esc(&receipt.owner_crate),
                esc(&receipt.schema_name),
                esc(&receipt.receipt_id),
                check_mark(Some(receipt.digest_verified)),
                esc(&receipt.content_digest),
                esc(&receipt.recorded_at),
            );
        }
        out.push_str("</table></div>");
    }
    if !detail.warnings.is_empty() {
        out.push_str("<h2>Warnings</h2><ul>");
        for warning in &detail.warnings {
            let _ = write!(out, "<li>{}</li>", esc(warning));
        }
        out.push_str("</ul>");
    }
    out
}

pub fn queue(view: &QueueViewV1) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "<p class=\"muted\">Queue root <span class=\"path\">{}</span>, namespace name <b>{}</b>. \
Read-only here; enqueue, lease, cancel and safe mode stay with <code>aidens-cli daemon</code>.</p>",
        esc(&view.queue_root),
        esc(&view.queue_name)
    );
    match &view.state {
        QueueStateViewV1::Ready {
            namespace_id,
            safe_mode_enabled,
            state_counts,
            jobs,
            active_leases,
            records_seen,
        } => {
            let _ = write!(
                out,
                "<dl class=\"facts\"><dt>Namespace</dt><dd class=\"id\">{}</dd><dt>Safe mode</dt><dd>{}</dd>\
<dt>Jobs</dt><dd>{}</dd><dt>Active leases</dt><dd>{}</dd><dt>Log records</dt><dd>{}</dd></dl>",
                esc(namespace_id),
                if *safe_mode_enabled {
                    "<b class=\"bad\">on</b>: risky jobs are blocked"
                } else {
                    "off"
                },
                esc(&state_counts
                    .iter()
                    .map(|(state, count)| format!("{count} {state}"))
                    .collect::<Vec<_>>()
                    .join(", ")),
                active_leases,
                records_seen,
            );
            if jobs.is_empty() {
                out.push_str("<p class=\"muted\">No jobs.</p>");
            } else {
                out.push_str("<div class=\"scroll\"><table><tr><th>State</th><th>Source</th><th>Risk</th><th>Updated</th><th>Job</th><th>Reason codes</th></tr>");
                for job in jobs {
                    let _ = write!(
                        out,
                        "<tr><td class=\"state-{state}\">{state}</td><td>{source}</td><td class=\"risk\">{risk}</td>\
<td>{updated}</td><td class=\"id\" title=\"{key}\">{job}</td><td>{codes}</td></tr>",
                        state = esc(&job.state),
                        source = esc(&job.source_kind),
                        risk = esc(&job.risk),
                        updated = time(&job.updated_at),
                        key = esc(&job.idempotency_key),
                        job = esc(&job.job_id),
                        codes = esc(&job.reason_codes.join(", ")),
                    );
                }
                out.push_str("</table></div>");
            }
        }
        QueueStateViewV1::NotCreated { log_path } => {
            let _ = write!(
                out,
                "<p class=\"muted\">No queue log at <span class=\"path\">{}</span> yet.</p>",
                esc(log_path)
            );
        }
        QueueStateViewV1::Failed(error) => {
            let _ = write!(
                out,
                "<p class=\"bad\">Could not read the queue: {}</p>",
                esc(error)
            );
        }
    }
    out.push_str("<h2>Recurring schedules</h2>");
    if view.schedules.is_empty() {
        out.push_str(
            "<p class=\"muted\">No schedule files. Put <code>RecurringScheduleV1</code> JSON \
(the same JSON <code>aidens-cli daemon recurring --schedule</code> takes) in <code>schedules/</code>.</p>",
        );
    } else {
        out.push_str("<div class=\"scroll\"><table><tr><th>Schedule</th><th>Rule</th><th>Next due</th><th>Catch-up</th><th>In queue</th><th>File</th></tr>");
        for schedule in &view.schedules {
            let next = match &schedule.next_due {
                Ok(at) => time(at),
                Err(error) => format!("<span class=\"bad\">{}</span>", esc(error)),
            };
            let _ = write!(
                out,
                "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td class=\"path\">{}</td></tr>",
                esc(&schedule.schedule_id),
                esc(&schedule.rule),
                next,
                schedule.max_catch_up,
                schedule.queued_jobs,
                esc(&schedule.file_name),
            );
        }
        out.push_str("</table></div>");
    }
    out
}

pub fn profiles(rows: &[ProfileRowV1], form_token: &str) -> String {
    let mut out = String::from(
        "<p>The selected profile filters which agents the start form offers. Plans come from \
<code>aidens-app-kit</code>; none grants a risky capability by default.</p>",
    );
    for row in rows {
        let _ = write!(
            out,
            "<section class=\"profile{selected}\"><h2>{id} <span class=\"muted\">{tier}</span></h2><p>{note}</p>\
<p><b>Tools on:</b> {on}</p><p><b>Tools off:</b> {off}</p>",
            selected = if row.selected { " selected" } else { "" },
            id = esc(&row.id),
            tier = esc(&row.support_tier),
            note = esc(&row.note),
            on = esc(&row.enabled_tool_bundles.join(", ")),
            off = esc(&row.disabled_tool_bundles.join(", ")),
        );
        if !row.risks.is_empty() {
            out.push_str("<ul>");
            for risk in &row.risks {
                let _ = write!(out, "<li>{}</li>", esc(risk));
            }
            out.push_str("</ul>");
        }
        if let Some(error) = &row.plan_error {
            let _ = write!(out, "<p class=\"bad\">{}</p>", esc(error));
        }
        match row.agent_spec_profile {
            Some(spec_profile) => {
                let _ = write!(
                    out,
                    "<p class=\"muted\">Agents run under it with <code>\"profile\": \"{}\"</code>.</p>",
                    esc(spec_profile)
                );
            }
            None => out.push_str(
                "<p class=\"muted\">The agent runner does not accept this profile yet \
(AgentSpecV1 takes coding, memory, research or custom-local), so no agent can be started under it.</p>",
            ),
        }
        if row.selected {
            out.push_str("<p><b>Selected.</b></p>");
        } else {
            let _ = write!(
                out,
                "<form method=\"post\" action=\"/profiles/select\"><input type=\"hidden\" name=\"form_token\" value=\"{}\">\
<input type=\"hidden\" name=\"profile\" value=\"{}\"><button>Select</button></form>",
                esc(form_token),
                esc(&row.id)
            );
        }
        out.push_str("</section>");
    }
    out
}

pub struct StartFormV1<'a> {
    pub agents: &'a [AgentOptionV1],
    pub permits: &'a [PermitOptionV1],
    pub selected_profile: &'a str,
    /// Human-readable provider/memory route the desktop was started with.
    pub route_summary: &'a str,
    pub preset_agent: Option<&'a str>,
    pub preset_task: Option<&'a str>,
    pub preset_permits: &'a [String],
    pub form_token: &'a str,
}

pub fn start_form(form: &StartFormV1<'_>) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "<p>Runs use the same runner as <code>aidens-cli agent run</code>. Route: <b>{}</b>. \
Selected profile: <b>{}</b>.</p>",
        esc(form.route_summary),
        esc(form.selected_profile)
    );
    let offered = form
        .agents
        .iter()
        .filter(|agent| agent.error.is_none())
        .collect::<Vec<_>>();
    if offered.is_empty() {
        out.push_str("<p class=\"muted\">No agents in <code>agents/</code> yet.</p>");
    } else {
        let _ = write!(
            out,
            "<form method=\"post\" action=\"/runs\" class=\"start\"><input type=\"hidden\" name=\"form_token\" value=\"{}\">\
<label>Agent <select name=\"agent\">",
            esc(form.form_token)
        );
        let fallback = offered
            .iter()
            .find(|agent| agent.matches_selected_profile)
            .or_else(|| offered.first())
            .map(|agent| agent.dir_name.as_str());
        let chosen = form.preset_agent.or(fallback);
        for agent in &offered {
            let _ = write!(
                out,
                "<option value=\"{dir}\"{selected}>{name} ({dir}, profile {profile}){mismatch}</option>",
                dir = esc(&agent.dir_name),
                selected = if Some(agent.dir_name.as_str()) == chosen {
                    " selected"
                } else {
                    ""
                },
                name = esc(&agent.display_name),
                profile = esc(&agent.spec_profile),
                mismatch = if agent.matches_selected_profile {
                    ""
                } else {
                    " · not the selected profile"
                },
            );
        }
        let task = form
            .preset_task
            .or_else(|| {
                offered
                    .iter()
                    .find(|agent| Some(agent.dir_name.as_str()) == chosen)
                    .and_then(|agent| agent.default_task.as_deref())
            })
            .unwrap_or("");
        let _ = write!(
            out,
            "</select></label><label>Task<textarea name=\"task\" rows=\"5\">{}</textarea></label>",
            esc(task)
        );
        if form.permits.is_empty() {
            out.push_str("<p class=\"muted\">No approved permits to attach.</p>");
        } else {
            out.push_str("<fieldset><legend>Attach approved permits</legend>");
            for permit in form.permits {
                let _ = write!(
                    out,
                    "<label class=\"check\"><input type=\"checkbox\" name=\"permit\" value=\"{id}\"{checked}> \
{tool} <span class=\"risk\">{risk}</span> in <span class=\"path\">{sandbox}</span> \
<span class=\"muted\">(approved by {by})</span></label>",
                    id = esc(&permit.decision_id),
                    checked = if form.preset_permits.contains(&permit.decision_id) {
                        " checked"
                    } else {
                        ""
                    },
                    tool = esc(&permit.tool_id),
                    risk = esc(&permit.risk),
                    sandbox = esc(&permit.sandbox_root),
                    by = esc(&permit.decided_by),
                );
            }
            out.push_str("</fieldset>");
        }
        out.push_str("<button class=\"approve\">Start run</button></form>");
    }
    for agent in form.agents.iter().filter(|agent| agent.error.is_some()) {
        let _ = write!(
            out,
            "<p class=\"bad\">agents/{}: {}</p>",
            esc(&agent.dir_name),
            esc(agent.error.as_deref().unwrap_or(""))
        );
    }
    let _ = write!(
        out,
        "<h2>New agent</h2><form method=\"post\" action=\"/agents\"><input type=\"hidden\" name=\"form_token\" value=\"{}\">\
<label>Directory name <input name=\"name\" value=\"local-coding\" pattern=\"[A-Za-z0-9._-]+\"></label>\
<button>Create from the local-coding template</button></form>\
<p class=\"muted\">Same as <code>aidens-cli agent new --template local-coding</code>: an agent spec, a task and a sandbox.</p>",
        esc(form.form_token)
    );
    out
}

pub fn error_page(message: &str) -> String {
    format!("<p class=\"bad\">{}</p>", esc(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_covers_markup_and_quotes() {
        assert_eq!(
            esc("<script>\"a\" & 'b'</script>"),
            "&lt;script&gt;&quot;a&quot; &amp; &#39;b&#39;&lt;/script&gt;"
        );
        assert_eq!(
            url_part("approval-request:ab/c d"),
            "approval-request%3Aab%2Fc%20d"
        );
    }
}
