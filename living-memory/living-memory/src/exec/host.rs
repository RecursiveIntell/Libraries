use std::path::Path;

use async_trait::async_trait;
use check_runner::ExecutionBackend as RunnerExecutionBackend;

use crate::config::ForgeConfig;
use crate::error::ForgeResult;
use crate::exec::backend::*;

/// Check if an environment variable key is allowed to pass through.
pub fn is_env_allowed(key: &str) -> bool {
    check_runner::is_env_allowed(key)
}

/// HostBackend — runs commands via tokio::process::Command with kill_on_drop,
/// or (via [`HostBackend::new_socket_free`]) via `std::process` with a blocking,
/// signal-free wait that creates no socket.
pub struct HostBackend {
    inner: check_runner::HostBackend,
}

impl HostBackend {
    pub fn new(config: &ForgeConfig) -> Self {
        Self {
            inner: check_runner::HostBackend::new(&crate::exec::backend::runner_config(config)),
        }
    }

    /// Host backend on the socket-free command path (no tokio process or
    /// signal driver, no socket syscall). Same environment, working
    /// directory, output capture, process-group kill and cancellation
    /// semantics as [`HostBackend::new`]. Never selected by
    /// [`select_backend`](crate::exec::select_backend); callers opt in
    /// explicitly in code (the R03 Forge executor does).
    pub fn new_socket_free(config: &ForgeConfig) -> Self {
        Self {
            inner: check_runner::HostBackend::new_socket_free(
                &crate::exec::backend::runner_config(config),
            ),
        }
    }

    /// Whether this backend uses the socket-free command path.
    pub fn is_socket_free(&self) -> bool {
        self.inner.is_socket_free()
    }
}

#[async_trait]
impl ExecutionBackend for HostBackend {
    fn kind(&self) -> ExecutionBackendKind {
        self.inner.kind()
    }

    async fn prepare_workspace(&self, fixture: &Path) -> ForgeResult<Workspace> {
        Ok(self.inner.prepare_workspace(fixture).await?)
    }

    async fn run_command(
        &self,
        workspace: &Path,
        program: &str,
        args: &[&str],
        env: &[(&str, &str)],
        timeout_secs: u64,
    ) -> ForgeResult<CommandOutput> {
        Ok(self
            .inner
            .run_command(workspace, program, args, env, timeout_secs)
            .await?)
    }

    async fn collect_logs(
        &self,
        fmt: &CommandOutput,
        clippy: &CommandOutput,
        test: &CommandOutput,
    ) -> ForgeResult<LogBundle> {
        Ok(self.inner.collect_logs(fmt, clippy, test).await?)
    }
}

/// Recursively copy a directory (public for container backend).
pub fn copy_dir_recursive_pub(src: &Path, dst: &Path) -> ForgeResult<()> {
    Ok(sandbox_workspace::copy_dir_recursive_pub(src, dst)?)
}
