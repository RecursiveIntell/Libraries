# AiDENs desktop app: what it is for and how it is built

Status: first version (`crates/aidens-desktop`), starter-local. It reads the
same files the CLI writes and decides approvals through the framework's own
permit contracts. It does not supervise the daemon, run unattended work, or
apply anything on its own.

## What the app is for

AiDENs is a local-first agent framework whose safety model depends on a person
in the loop:

- every side-effect tool (patch apply, run checks, shell, network) is off until
  an operator grants a scoped permit, and a run that needs one stops with an
  `ApprovalRequestV1` in its `run-report.json` and an abstention receipt;
- every run leaves evidence: a run directory with `run-report.json`, a
  `AiDENsRunBundleV3` run bundle, a run bundle store index with a content
  digest, and a hash-chained canonical receipt log;
- the daemon queue (`aidens-queue-kit`) holds jobs from one-shot and recurring
  schedules and wake signals, with safe mode and leases;
- starter profiles (`aidens-app-kit`) say which tools are on and which risks
  need a permit.

Today all of this is reached through `aidens-cli` and JSON files. The parts a
person actually has to do, again and again, are:

1. see what ran, what it produced, and whether its evidence checks out;
2. see what is waiting for a decision and approve or deny it, knowing exactly
   what the permit covers;
3. start a run (or re-run with a permit just granted);
4. watch the queue and schedules;
5. see the profiles and pick the one to work under.

So the app is an operator console more than an editor or a chat window. Its
most important property is that approvals are trustworthy: the screen shows the
real request, and the decision is built from that request, not from anything
the screen sends back.

## Options weighed

| | Tauri 2 (webview + JS) | Native Rust GUI (egui/eframe; iced, Slint similar) | Local web UI served by Rust (axum, server-rendered HTML) |
|---|---|---|---|
| Uses AiDENs crates in-process, no translation layer | Rust backend yes, but every screen crosses IPC into a JS/TS front end with mirrored types | Yes, fully | Yes: handlers call the crates and render their types directly |
| Approval trust | Good (custom protocol, no network listener); front-end code is a second place where scope could be misread | Best locally: no listener at all | Good with care: loopback bind, per-launch session token, Host check, same-origin and form-token checks on posts, no scripts, strict CSP |
| Linux / Hyprland | WebKitGTK; works, but WebKitGTK on Wayland has known rendering and DMA-buf issues | winit on Wayland works; needs a GL or Vulkan driver at run time | Any browser; `chromium --app=URL` gives a bare window that tiles like any app |
| Phone over Tailscale | No (Tauri mobile is a separate build) | No | Yes: `--bind <tailscale-ip>:7878`, same pages, already responsive |
| Build weight and CI | Needs `libwebkit2gtk-4.1-dev` and friends on every Linux runner, plus a JS toolchain | Pure Rust build, but large (wgpu or glow, winit); screenshot tests need a GPU or software Vulkan | Pure Rust, small (axum on the hyper and tower already in the lock file); no system packages |
| Headless testing | Front end needs a browser test harness | Logic testable; rendering tests need a GPU adapter | Whole app testable with plain HTTP requests in `cargo test` |
| One developer with AI help | Two languages, two type systems, IPC glue | One language; immediate-mode code mixes layout and state | One language; HTML is simple to read, write and review |

Tauri was the natural default because the Libraries already have Tauri crates
(`tauri-queue`, `tauri-react-hooks`, `stack-monitor-desktop`,
`demo-tauri-libraries`). It was not chosen because the job here is mostly
read, check and decide, which does not need a rich client, and because every
WebKitGTK dependency would land on the limited GitHub Actions minutes.

## Choice

**A local web UI served by a Rust process (axum, server-rendered HTML, no
JavaScript), opened in a browser or an app-mode browser window.**

Why it fits best:

- the screens are built straight from `RunReportV1`, `ApprovalRequestV1`,
  `AiDENsRunBundleV3`, `QueueSnapshotV1` and the profile plans, with no copy of
  those types in another language;
- it is the only option that serves both the desktop and a phone over Tailscale
  from one build, which matters for approvals: a run or a scheduled job that
  needs a permit can be approved from wherever the operator is;
- it adds no system packages and builds in the normal `cargo` gates, so CI cost
  does not change;
- the whole app, including approve, deny and starting runs, is tested headless
  in `cargo test`.

Runner-up: **egui/eframe**. It would give a true native window with no network
listener at all, which is the strongest local trust story, and still use the
crates in-process. It loses on phone access, on build weight (graphics stack in
every build) and on headless testing of the rendered screens. If phone access
stops mattering, or a no-listener mode is wanted, the `model` layer below can
drive an egui front end unchanged.

A Tauri or other webview wrapper can still be added later as a thin window
around the same server; nothing in the app depends on being in a browser tab.

## How it is built

```
crates/aidens-desktop/
  src/workspace.rs  reads the existing stores (run dirs, receipt logs, run
                    bundle store, daemon queue, schedule files, decision log)
  src/approvals.rs  operator choice -> ApprovalDecisionV1 via permit contracts
  src/runs.rs       starts a run with aidens-cli's own agent_run_command
  src/model.rs      view models for every screen (tested without rendering)
  src/html.rs       renders view models; every value escaped
  src/server.rs     axum routes and the trust checks
  src/main.rs       aidens-desktop binary
  tests/desktop_flow.rs  end-to-end over HTTP with a real workspace
```

### Workspace layout

```
<workspace>/
  agents/<name>/agent.json, task.md, sandbox/   (aidens-cli agent new)
  runs/<UTC time>-<digest>/                      (aidens-cli agent run --out)
  approvals/canonical-receipts.ndjson            decision log (CanonicalEventLog)
  schedules/*.json                               RecurringScheduleV1 definitions
  queue/queue.ndjson                             daemon queue (aidens-cli daemon --root)
```

No new store is invented. Run directories are exactly what `aidens-cli agent
run` writes. The decision log is an `aidens-receipts` `CanonicalEventLog`:
append-only, hash-chained, one record per `ApprovalDecisionV1`, keyed by the
decision's content-derived ID. Schedule files are the same JSON
`aidens-cli daemon recurring --schedule` takes.

### Approval flow

1. A run that needs a side-effect tool records `ApprovalRequestV1`s in its
   `run-report.json` (content-derived `request_id`).
2. The approvals screen lists requests with no decision yet, from every run.
   The same request from two runs has the same ID and is listed once.
3. Approve or deny posts only the run directory name, the request ID and the
   session's form token. The server reads the request back from the run,
   refuses it if its ID does not match its content or if it is already decided,
   then builds the decision in `aidens-permit-kit`:
   - approve: `PermitPolicyV1::approve_request` (new in this change) builds
     `PermitGrantV1::scoped(risk, tool_id, sandbox_root, operator)`, checks it
     allows exactly that tool and sandbox and nothing else, and wraps it in
     `ApprovalDecisionV1::approved`;
   - deny: `PermitPolicyV1::deny_request`.
4. The decision is appended to the decision log.
5. Approving never re-runs anything. The start form lists approved decisions;
   attaching one passes it to the runner as `--permit-json`, the same input
   `aidens-cli permit approve` produces. A later denial of the same request
   withdraws it from the form and from new runs.

### Fit with the earlier UI design notes

`docs/prior-design-packet/10_QUEUE_SCHEDULE_DAEMON_UI_MODEL.md` planned an
`aidens-tauri-kit` that must not construct providers, mutate queue state or own
approvals, with GUI and CLI as clients of a daemon. This app keeps those rules
where they apply today:

- the queue screen is read-only;
- approval decisions are built by `aidens-permit-kit` and stored through
  `aidens-receipts`; the app only displays requests and passes the choice on;
- runs are started through `aidens-cli`'s own `agent_run_command`, so the runner
  (not the app) builds the provider route from the agent spec;
- there is no supervised daemon process yet, so the app reads the stores
  directly. When a daemon owns runtime state, the app's `workspace` layer is
  the one place to replace with a daemon client.

### Trust checks on the server

- Listens on `127.0.0.1:7878` unless `--bind` says otherwise.
- A 32-byte session token from the OS random source is printed at start; the
  first visit carries it as `?token=` and gets an `HttpOnly; SameSite=Strict`
  cookie. Requests without it get 401.
- The `Host` header must match the listen address (or `--allow-host` names),
  which blocks DNS rebinding.
- Posts with a cross-origin `Origin` are refused, and every post must carry a
  second per-launch form token.
- Pages contain no scripts. The content security policy is
  `default-src 'none'; style-src 'self'; form-action 'self'; frame-ancestors 'none'`.
- Notices after an action are fixed messages chosen by code; request text is
  never echoed back unescaped.

## Running it

```bash
cd AiDENs
cargo run -p aidens-desktop -- --workspace ~/aidens-workspace
# prints: aidens-desktop: open http://127.0.0.1:7878/?token=...
# open it in a browser, or as an app window:
chromium --app="http://127.0.0.1:7878/?token=..."
```

From a phone on the tailnet: `--bind <tailscale-ip>:7878` (and
`--allow-host <machine>.<tailnet>.ts.net:7878` for the MagicDNS name), then
open the printed address on the phone. The token is still required.

## Screenshots

Rendered headless from a demo workspace (one run that stopped for permits, the
patch permit approved in the app, a second run that applied the patch with it,
and a queue with a schedule and a wake job):

- [Overview](desktop-app/overview.jpg)
- [Approval review](desktop-app/approval-review.jpg)
- [Run detail with receipts](desktop-app/run-detail.jpg)
- [Queue and schedules](desktop-app/queue.jpg)

## Limits of this version

- Runs use the agent runner's local mock provider route; `AgentSpecV1` local
  runs accept no other provider today.
- The agent runner accepts the `coding`, `memory`, `research` and
  `custom-local` profiles only. The profile picker shows all six plans and
  filters agents by the selected one; `desktop-assistant`, `chat-only` and
  `autonomous-daemon` cannot start agents yet.
- The queue screen is read-only. Enqueue, lease, cancel, drain and safe mode
  stay with `aidens-cli daemon`.
- A run started from the app blocks that request until the run finishes
  (seconds with the mock provider). Long runs would need a background job list.
- Approval requests are found in runs' `run-report.json`. Jobs in the daemon
  queue do not carry approval requests yet, so a queued risky job cannot be
  approved from here.
- One operator per launch (`--operator`, default `$USER`).
