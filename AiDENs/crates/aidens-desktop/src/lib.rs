//! AiDENs desktop app.
//!
//! A local, single-operator window onto an AiDENs workspace: runs and their
//! receipts, pending approval requests with approve and deny, the daemon
//! queue and recurring schedules, the starter profiles, and starting a run.
//!
//! The app is a small HTTP server in the same process as the AiDENs crates
//! it reads, so every screen is built from the framework's own types with no
//! translation layer. It renders plain HTML with no scripts and opens in a
//! browser window; see `docs/desktop-app.md` for why.
//!
//! Layers, each testable without a display:
//! - [`workspace`] reads the existing stores (run directories, receipt logs,
//!   run bundle store, daemon queue, schedule files, decision log);
//! - [`approvals`] turns an operator choice into an `ApprovalDecisionV1`
//!   through the permit contracts and records it;
//! - [`runs`] starts a run with the same function as `aidens-cli agent run`;
//! - [`model`] builds the view models every screen shows;
//! - [`html`] renders them; [`server`] serves them with the trust checks.

pub mod approvals;
pub mod html;
pub mod model;
pub mod runs;
pub mod server;
pub mod workspace;

pub use server::{random_token, router, DesktopConfigV1};
pub use workspace::{DesktopWorkspaceV1, QueueLocationV1};
