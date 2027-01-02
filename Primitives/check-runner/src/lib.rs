//! # check-runner
//!
//! Host and container execution surface for patch verification.
//!
//! This Tier 3 crate prepares workspaces, runs validation commands, captures
//! effects, and normalizes command output for higher-level scoring and
//! attribution. It is execution infrastructure, not a policy owner.

use std::path::Path;
use std::time::{Duration, Instant};

use async_trait::async_trait;

pub use effect_signature::{EffectSignature, LocatedEffect};
pub use sandbox_workspace::{PatchedWorkspace, Workspace};

#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("policy error: {0}")]
    Policy(#[from] forge_policy::PolicyError),

    #[error("workspace error: {0}")]
    Workspace(#[from] sandbox_workspace::WorkspaceError),

    #[error("command timeout after {timeout_secs}s: {command}")]
    CommandTimeout { command: String, timeout_secs: u64 },

    #[error("command failed (exit {exit_code}): {command}")]
    CommandFailed { command: String, exit_code: i32 },

    #[error("sealed mode unsupported for runtime: {runtime}")]
    SealedModeUnsupported { runtime: String },

    #[error("no container runtime found")]
    NoContainerRuntime,

    #[error("{0}")]
    Other(String),
}

#[derive(Debug, Clone)]
pub struct BackendConfig {
    pub mode: String,
    pub execution_backend_preference: String,
    pub container_runtime_preference: String,
    pub sealed_allow_host_backend: bool,
    pub rust_image: String,
    pub command_timeout_secs: u64,
    pub memory_limit: String,
    pub cpu_limit: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CheckKind {
    #[default]
    Fmt,
    Clippy,
    Test,
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct ParsedCheckOutput {
    pub check_kind: CheckKind,
    pub exit_code: i32,
    pub effects: Vec<LocatedEffect>,
    pub raw_stdout: String,
    pub raw_stderr: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CommandTimings {
    pub fmt_ms: u64,
    pub clippy_ms: u64,
    pub test_ms: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LogBundle {
    pub fmt_stdout: String,
    pub fmt_stderr: String,
    pub clippy_stdout: String,
    pub clippy_stderr: String,
    pub test_stdout: String,
    pub test_stderr: String,
    pub timings: CommandTimings,
}

#[derive(Debug, Clone)]
pub struct CheckResult {
    pub fmt_pass: bool,
    pub clippy_pass: bool,
    pub test_pass: bool,
    pub fmt_output: ParsedCheckOutput,
    pub clippy_output: ParsedCheckOutput,
    pub test_output: ParsedCheckOutput,
    pub total_duration_ms: u64,
}

impl CheckResult {
    pub fn all_pass(&self) -> bool {
        self.fmt_pass && self.clippy_pass && self.test_pass
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ExecutionBackendKind {
    Host,
    Container,
}

#[derive(Debug, Clone)]
pub struct CheckCommand {
    pub kind: CheckKind,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CommandOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub duration_ms: u64,
}

#[async_trait]
pub trait ExecutionBackend: Send + Sync {
    fn kind(&self) -> ExecutionBackendKind;

    async fn prepare_workspace(&self, fixture: &Path) -> Result<Workspace, RunnerError>;

    async fn run_command(
        &self,
        workspace: &Path,
        program: &str,
        args: &[&str],
        env: &[(&str, &str)],
        timeout_secs: u64,
    ) -> Result<CommandOutput, RunnerError>;

    async fn collect_logs(
        &self,
        fmt: &CommandOutput,
        clippy: &CommandOutput,
        test: &CommandOutput,
    ) -> Result<LogBundle, RunnerError>;
}

pub fn is_env_allowed(key: &str) -> bool {
    forge_policy::is_env_allowed(key)
}

/// Runs checks directly on this machine, as the current user.
///
/// This is not for code you don't trust. The environment is filtered, but a check can still read
/// the user's files, such as Cargo's saved registry login, and use the network. Use the container
/// backend for that.
pub struct HostBackend {
    timeout_secs: u64,
    /// When set, child processes are spawned and reaped with `std::process`
    /// and a blocking, signal-free wait. No tokio process or signal driver is
    /// used, so the path creates no socket (the signal driver's wake pipe is a
    /// `socketpair`). See [`HostBackend::new_socket_free`].
    socket_free: bool,
}

/// Ordinary process-group cleanup, not containment against setsid escapes.
#[cfg(unix)]
struct OwnedProcessGroup {
    pid: i32,
    armed: bool,
}

#[cfg(unix)]
impl Drop for OwnedProcessGroup {
    fn drop(&mut self) {
        if self.armed {
            check_runner_sys::kill_process_group(self.pid);
        }
    }
}

impl HostBackend {
    pub fn new(config: &BackendConfig) -> Self {
        Self {
            timeout_secs: config.command_timeout_secs,
            socket_free: false,
        }
    }

    /// Host backend whose command path creates no socket and needs neither the
    /// tokio process driver nor the tokio signal driver.
    ///
    /// Environment, working directory, captured output, process-group kill on
    /// timeout and on cancellation, and the `CommandOutput` / `RunnerError`
    /// shapes are identical to [`HostBackend::new`]. The child is spawned with
    /// `std::process::Command`, waited on a blocking thread (`spawn_blocking`)
    /// and the timeout is a monotonic deadline polled with `try_wait`, so the
    /// async runtime only needs a blocking pool (and a time driver is not
    /// required by this path).
    pub fn new_socket_free(config: &BackendConfig) -> Self {
        Self {
            timeout_secs: config.command_timeout_secs,
            socket_free: true,
        }
    }

    /// Whether this backend uses the socket-free command path.
    pub fn is_socket_free(&self) -> bool {
        self.socket_free
    }
}

/// Build the host child command: cleared environment re-populated from the
/// allow-list, fixed overrides, caller env, piped stdout/stderr and (on Unix)
/// its own process group. Shared by the tokio and socket-free paths so the
/// two cannot drift.
fn host_command(
    workspace: &Path,
    program: impl AsRef<std::ffi::OsStr>,
    args: &[&str],
    env: &[(&str, &str)],
) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    command.args(args);
    command.current_dir(workspace);
    command.env_clear();

    for (key, value) in std::env::vars() {
        if is_env_allowed(&key) {
            command.env(&key, &value);
        }
    }

    command.env("CARGO_TERM_COLOR", "never");
    command.env("RUST_BACKTRACE", "0");
    for (key, value) in env {
        command.env(key, value);
    }

    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
}

/// Resolve a bare program name the way `execvp` would in the child, so the
/// socket-free path can spawn an absolute path.
///
/// Why: when a command sets `PATH` in the child environment and the program
/// is a bare name, Rust's std cannot use `posix_spawn` (it must search the
/// child's `PATH`, not ours) and falls back to fork/exec, which on Linux opens
/// a `socketpair(AF_UNIX, SOCK_SEQPACKET)` for pidfd/exec-error reporting. A
/// no-socket seccomp sandbox denies that. An absolute program keeps std on the
/// `posix_spawn` path, which needs no socket.
///
/// Semantics mirror `execvp` against the child's effective `PATH`: entries in
/// order, an empty entry means the child's working directory, relative entries
/// are relative to it, the first executable regular file wins; if a match was
/// found but none was executable the error is `EACCES`, else `ENOENT`. With
/// no `PATH` in the child environment, or a program containing `/`, the
/// program is returned unchanged (std already uses `posix_spawn` then).
/// The name is resolved immediately before spawn; a concurrent PATH-directory
/// mutation between resolution and spawn is out of scope (same as `execvp`).
#[cfg(unix)]
fn resolve_program_for_spawn(
    program: &str,
    workspace: &Path,
    child_path: Option<&std::ffi::OsStr>,
) -> std::io::Result<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let Some(child_path) = child_path else {
        return Ok(program.into());
    };
    if program.contains('/') {
        return Ok(program.into());
    }
    let mut saw_unexecutable = false;
    for entry in std::env::split_paths(child_path) {
        let dir = if entry.as_os_str().is_empty() {
            workspace.to_path_buf()
        } else if entry.is_relative() {
            workspace.join(entry)
        } else {
            entry
        };
        let candidate = dir.join(program);
        match std::fs::metadata(&candidate) {
            Ok(metadata) if metadata.is_file() => {
                if metadata.permissions().mode() & 0o111 != 0 {
                    return Ok(candidate);
                }
                saw_unexecutable = true;
            }
            _ => {}
        }
    }
    Err(std::io::Error::from_raw_os_error(if saw_unexecutable {
        libc_errno::EACCES
    } else {
        libc_errno::ENOENT
    }))
}

/// The two errno values `execvp` reports for a failed PATH search.
#[cfg(unix)]
mod libc_errno {
    pub const ENOENT: i32 = 2;
    pub const EACCES: i32 = 13;
}

/// The `PATH` a child built by [`host_command`] will see, read back from the
/// command itself so it cannot drift from the environment construction.
#[cfg(unix)]
fn child_path_of(command: &std::process::Command) -> Option<std::ffi::OsString> {
    command
        .get_envs()
        .filter(|(key, _)| *key == "PATH")
        .last()
        .and_then(|(_, value)| value.map(std::ffi::OsStr::to_os_string))
}

/// Poll bounds for the signal-free wait. Latency of noticing exit,
/// cancellation or the deadline is at most `MAX_POLL`.
#[cfg(unix)]
const MIN_POLL: Duration = Duration::from_millis(1);
#[cfg(unix)]
const MAX_POLL: Duration = Duration::from_millis(20);

/// Group guard for the socket-free path. Dropping it while armed (future
/// cancellation) kills the whole process group synchronously and tells the
/// blocking waiter to stop.
#[cfg(unix)]
struct SocketFreeGroup {
    pid: i32,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set by the supervisor once the leader is reaped; the group id may then
    /// no longer be ours, so the guard must not signal it.
    reaped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    armed: bool,
}

#[cfg(unix)]
impl Drop for SocketFreeGroup {
    fn drop(&mut self) {
        if self.armed && !self.reaped.load(std::sync::atomic::Ordering::SeqCst) {
            self.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
            check_runner_sys::kill_process_group(self.pid);
        }
    }
}

enum SocketFreeOutcome {
    Finished(std::process::Output),
    TimedOut,
    Cancelled,
    WaitFailed(std::io::Error),
}

/// Blocking supervisor: reads both pipes on helper threads, polls `try_wait`
/// against a deadline, and kills the process group on timeout or cancellation.
/// Like `wait_with_output`, it finishes only when the leader has exited and
/// both pipes have reached EOF.
#[cfg(unix)]
fn supervise_socket_free(
    child: std::process::Child,
    pid: i32,
    deadline: Instant,
    cancel: &std::sync::atomic::AtomicBool,
    reaped: &std::sync::atomic::AtomicBool,
) -> SocketFreeOutcome {
    let outcome = supervise_loop(child, pid, deadline, cancel);
    reaped.store(true, std::sync::atomic::Ordering::SeqCst);
    outcome
}

#[cfg(unix)]
fn supervise_loop(
    mut child: std::process::Child,
    pid: i32,
    deadline: Instant,
    cancel: &std::sync::atomic::AtomicBool,
) -> SocketFreeOutcome {
    use std::io::Read;
    use std::sync::atomic::Ordering;

    fn reader<R: Read + Send + 'static>(
        pipe: Option<R>,
    ) -> Option<std::thread::JoinHandle<Vec<u8>>> {
        pipe.map(|mut pipe| {
            std::thread::spawn(move || {
                let mut buffer = Vec::new();
                let _ = pipe.read_to_end(&mut buffer);
                buffer
            })
        })
    }
    let stdout = reader(child.stdout.take());
    let stderr = reader(child.stderr.take());

    let mut poll = MIN_POLL;
    let mut status = None;
    loop {
        if cancel.load(Ordering::SeqCst) {
            check_runner_sys::kill_process_group(pid);
            let _ = child.kill();
            let _ = child.wait();
            return SocketFreeOutcome::Cancelled;
        }
        if status.is_none() {
            match child.try_wait() {
                Ok(Some(exit)) => status = Some(exit),
                Ok(None) => {}
                Err(error) => {
                    check_runner_sys::kill_process_group(pid);
                    let _ = child.kill();
                    let _ = child.wait();
                    return SocketFreeOutcome::WaitFailed(error);
                }
            }
        }
        let done = |handle: &Option<std::thread::JoinHandle<Vec<u8>>>| match handle {
            Some(handle) => handle.is_finished(),
            None => true,
        };
        let readers_done = done(&stdout) && done(&stderr);
        if let (Some(exit), true) = (status, readers_done) {
            let collect = |handle: Option<std::thread::JoinHandle<Vec<u8>>>| {
                handle
                    .map(|handle| handle.join().unwrap_or_default())
                    .unwrap_or_default()
            };
            return SocketFreeOutcome::Finished(std::process::Output {
                status: exit,
                stdout: collect(stdout),
                stderr: collect(stderr),
            });
        }
        if Instant::now() >= deadline {
            // Whole group, as in the tokio path; the leader may already have
            // been reaped (descendants holding the pipes), so reap it only if
            // still unreaped.
            check_runner_sys::kill_process_group(pid);
            if status.is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
            return SocketFreeOutcome::TimedOut;
        }
        std::thread::sleep(poll);
        poll = (poll * 2).min(MAX_POLL);
    }
}

impl HostBackend {
    #[cfg(unix)]
    async fn run_command_socket_free(
        &self,
        workspace: &Path,
        program: &str,
        args: &[&str],
        env: &[(&str, &str)],
        timeout: u64,
    ) -> Result<CommandOutput, RunnerError> {
        use std::os::unix::process::CommandExt;
        let start = Instant::now();
        let spawn_error = |error: std::io::Error| {
            RunnerError::Other(format!("failed to spawn {program}: {error}"))
        };
        // Same environment construction as the tokio path; only the program
        // is made absolute (argv[0] preserved) so std stays on posix_spawn.
        let probe = host_command(workspace, program, args, env);
        let resolved =
            resolve_program_for_spawn(program, workspace, child_path_of(&probe).as_deref())
                .map_err(spawn_error)?;
        let mut command = host_command(workspace, &resolved, args, env);
        command.arg0(program);
        let child = command.spawn().map_err(spawn_error)?;
        let pid = child.id() as i32;
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        // Armed from the moment the child exists: dropping this future at any
        // await point kills the whole group.
        let reaped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut group = SocketFreeGroup {
            pid,
            cancel: cancel.clone(),
            reaped: reaped.clone(),
            armed: true,
        };
        let deadline = start + Duration::from_secs(timeout);
        let supervisor = tokio::task::spawn_blocking(move || {
            supervise_socket_free(child, pid, deadline, &cancel, &reaped)
        });
        let joined = supervisor.await;
        // The supervisor has finished and reaped the leader; nothing is left
        // for the guard to kill on a normal result.
        group.armed = !matches!(&joined, Ok(SocketFreeOutcome::Finished(_)));

        let duration_ms = start.elapsed().as_millis() as u64;
        match joined {
            Ok(SocketFreeOutcome::Finished(output)) => Ok(CommandOutput {
                stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).to_string(),
                exit_code: output.status.code().unwrap_or(-1),
                duration_ms,
            }),
            Ok(SocketFreeOutcome::WaitFailed(error)) => Err(RunnerError::Other(format!(
                "command {program} failed: {error}"
            ))),
            Ok(SocketFreeOutcome::TimedOut) => Err(RunnerError::CommandTimeout {
                command: format!("{program} {}", args.join(" ")),
                timeout_secs: timeout,
            }),
            Ok(SocketFreeOutcome::Cancelled) | Err(_) => Err(RunnerError::Other(format!(
                "command {program} failed: supervisor cancelled"
            ))),
        }
    }

    #[cfg(not(unix))]
    async fn run_command_socket_free(
        &self,
        _workspace: &Path,
        _program: &str,
        _args: &[&str],
        _env: &[(&str, &str)],
        _timeout: u64,
    ) -> Result<CommandOutput, RunnerError> {
        Err(RunnerError::Other(
            "socket-free host command path is unix-only".into(),
        ))
    }
}

#[async_trait]
impl ExecutionBackend for HostBackend {
    fn kind(&self) -> ExecutionBackendKind {
        ExecutionBackendKind::Host
    }

    async fn prepare_workspace(&self, fixture: &Path) -> Result<Workspace, RunnerError> {
        Ok(sandbox_workspace::prepare_workspace(fixture)?)
    }

    async fn run_command(
        &self,
        workspace: &Path,
        program: &str,
        args: &[&str],
        env: &[(&str, &str)],
        timeout_secs: u64,
    ) -> Result<CommandOutput, RunnerError> {
        let timeout = if timeout_secs > 0 {
            timeout_secs
        } else {
            self.timeout_secs
        };

        if self.socket_free {
            return self
                .run_command_socket_free(workspace, program, args, env, timeout)
                .await;
        }

        let start = Instant::now();
        let mut command =
            tokio::process::Command::from(host_command(workspace, program, args, env));
        command.kill_on_drop(true);

        let child = command
            .spawn()
            .map_err(|error| RunnerError::Other(format!("failed to spawn {program}: {error}")))?;
        #[cfg(unix)]
        let child_pid = child
            .id()
            .ok_or_else(|| RunnerError::Other("spawned command has no process identity".into()))?
            as i32;
        let wait = child.wait_with_output();
        tokio::pin!(wait);
        // Declared after wait: cancellation drops the group guard before the
        // child's wait future. Kill-on-drop of just the leader is insufficient.
        #[cfg(unix)]
        let mut group = OwnedProcessGroup {
            pid: child_pid,
            armed: true,
        };
        let output = tokio::time::timeout(Duration::from_secs(timeout), &mut wait).await;

        #[cfg(unix)]
        if matches!(&output, Ok(Ok(_))) {
            group.armed = false;
        }

        let duration_ms = start.elapsed().as_millis() as u64;
        match output {
            Ok(Ok(output)) => Ok(CommandOutput {
                stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).to_string(),
                exit_code: output.status.code().unwrap_or(-1),
                duration_ms,
            }),
            Ok(Err(error)) => Err(RunnerError::Other(format!(
                "command {program} failed: {error}"
            ))),
            Err(_) => {
                // The armed guard handles both timeout and future cancellation.
                Err(RunnerError::CommandTimeout {
                    command: format!("{program} {}", args.join(" ")),
                    timeout_secs: timeout,
                })
            }
        }
    }

    async fn collect_logs(
        &self,
        fmt: &CommandOutput,
        clippy: &CommandOutput,
        test: &CommandOutput,
    ) -> Result<LogBundle, RunnerError> {
        Ok(LogBundle {
            fmt_stdout: fmt.stdout.clone(),
            fmt_stderr: fmt.stderr.clone(),
            clippy_stdout: clippy.stdout.clone(),
            clippy_stderr: clippy.stderr.clone(),
            test_stdout: test.stdout.clone(),
            test_stderr: test.stderr.clone(),
            timings: CommandTimings {
                fmt_ms: fmt.duration_ms,
                clippy_ms: clippy.duration_ms,
                test_ms: test.duration_ms,
            },
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerRuntime {
    Docker,
    Podman,
    Nerdctl,
}

#[cfg(feature = "container")]
impl ContainerRuntime {
    fn command(&self) -> &str {
        match self {
            Self::Docker => "docker",
            Self::Podman => "podman",
            Self::Nerdctl => "nerdctl",
        }
    }

    fn network_flag(&self) -> &str {
        match self {
            Self::Docker | Self::Podman => "--network=none",
            Self::Nerdctl => "--net=none",
        }
    }
}

#[cfg(feature = "container")]
pub struct ContainerBackend {
    runtime: ContainerRuntime,
    rust_image: String,
    timeout_secs: u64,
    sealed: bool,
    memory_limit: String,
    cpu_limit: String,
}

#[cfg(feature = "container")]
impl ContainerBackend {
    pub fn new(config: &BackendConfig) -> Result<Self, RunnerError> {
        let runtime = detect_runtime(&config.container_runtime_preference)?;
        tracing::info!("container backend: detected runtime {:?}", runtime);

        Ok(Self {
            runtime,
            rust_image: config.rust_image.clone(),
            timeout_secs: config.command_timeout_secs,
            sealed: config.mode == "sealed_local",
            memory_limit: config.memory_limit.clone(),
            cpu_limit: config.cpu_limit.clone(),
        })
    }

    pub fn runtime(&self) -> ContainerRuntime {
        self.runtime
    }

    fn build_run_args(
        &self,
        workspace: &Path,
        program: &str,
        argv: &[&str],
        env: &[(&str, &str)],
    ) -> Result<Vec<String>, RunnerError> {
        let canonical = workspace.canonicalize().map_err(|error| {
            RunnerError::Other(format!("cannot canonicalize workspace: {error}"))
        })?;
        #[cfg(not(target_os = "windows"))]
        if canonical.to_string_lossy().contains(':') {
            return Err(RunnerError::Other(
                "workspace path contains ':' which would corrupt docker -v syntax".into(),
            ));
        }

        let mut args = vec!["run".to_string(), "--rm".to_string()];
        args.push("-v".to_string());
        args.push(format!("{}:/workspace:rw", canonical.display()));
        args.push("-w".to_string());
        args.push("/workspace".to_string());
        args.push(format!("--memory={}", self.memory_limit));
        args.push(format!("--cpus={}", self.cpu_limit));
        if self.sealed {
            args.push(self.runtime.network_flag().to_string());
        }
        for (key, value) in env {
            args.push("-e".to_string());
            args.push(format!("{key}={value}"));
        }
        args.push(self.rust_image.clone());
        // Preserve argv exactly: `sh -c 'exec "$@"' sh <program> <args...>` passes every
        // argument as a positional parameter and executes the program without shell parsing.
        args.push("sh".to_string());
        args.push("-c".to_string());
        args.push("exec \"$@\"".to_string());
        args.push("sh".to_string());
        args.push(program.to_string());
        for arg in argv {
            args.push(arg.to_string());
        }
        Ok(args)
    }
}

#[cfg(feature = "container")]
#[async_trait]
impl ExecutionBackend for ContainerBackend {
    fn kind(&self) -> ExecutionBackendKind {
        ExecutionBackendKind::Container
    }

    async fn prepare_workspace(&self, fixture: &Path) -> Result<Workspace, RunnerError> {
        Ok(sandbox_workspace::prepare_workspace(fixture)?)
    }

    async fn run_command(
        &self,
        workspace: &Path,
        program: &str,
        args: &[&str],
        env: &[(&str, &str)],
        timeout_secs: u64,
    ) -> Result<CommandOutput, RunnerError> {
        let timeout = if timeout_secs > 0 {
            timeout_secs
        } else {
            self.timeout_secs
        };

        let command_label = if args.is_empty() {
            program.to_string()
        } else {
            format!("{} {}", program, args.join(" "))
        };
        let run_args = self.build_run_args(workspace, program, args, env)?;

        let start = Instant::now();
        let child = tokio::process::Command::new(self.runtime.command())
            .args(&run_args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                RunnerError::Other(format!(
                    "failed to spawn container runtime {}: {error}",
                    self.runtime.command()
                ))
            })?;

        let output =
            tokio::time::timeout(Duration::from_secs(timeout), child.wait_with_output()).await;
        let duration_ms = start.elapsed().as_millis() as u64;

        match output {
            Ok(Ok(output)) => Ok(CommandOutput {
                stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).to_string(),
                exit_code: output.status.code().unwrap_or(-1),
                duration_ms,
            }),
            Ok(Err(error)) => Err(RunnerError::Other(format!(
                "container command failed: {error}"
            ))),
            Err(_) => Err(RunnerError::CommandTimeout {
                command: command_label,
                timeout_secs: timeout,
            }),
        }
    }

    async fn collect_logs(
        &self,
        fmt: &CommandOutput,
        clippy: &CommandOutput,
        test: &CommandOutput,
    ) -> Result<LogBundle, RunnerError> {
        HostBackend {
            timeout_secs: self.timeout_secs,
            socket_free: false,
        }
        .collect_logs(fmt, clippy, test)
        .await
    }
}

#[cfg(feature = "container")]
pub fn detect_runtime(preference: &str) -> Result<ContainerRuntime, RunnerError> {
    match preference {
        "docker" => probe_runtime("docker").ok_or(RunnerError::NoContainerRuntime),
        "podman" => probe_runtime("podman").ok_or(RunnerError::NoContainerRuntime),
        "nerdctl" => probe_runtime("nerdctl").ok_or(RunnerError::NoContainerRuntime),
        _ => {
            if let Some(runtime) = probe_runtime("docker") {
                return Ok(runtime);
            }
            if let Some(runtime) = probe_runtime("podman") {
                return Ok(runtime);
            }
            if let Some(runtime) = probe_runtime("nerdctl") {
                return Ok(runtime);
            }
            Err(RunnerError::NoContainerRuntime)
        }
    }
}

#[cfg(feature = "container")]
fn probe_runtime(name: &str) -> Option<ContainerRuntime> {
    let result = std::process::Command::new(name)
        .arg("version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    match result {
        Ok(status) if status.success() => match name {
            "docker" => Some(ContainerRuntime::Docker),
            "podman" => Some(ContainerRuntime::Podman),
            "nerdctl" => Some(ContainerRuntime::Nerdctl),
            _ => None,
        },
        _ => None,
    }
}

pub fn select_backend(config: &BackendConfig) -> Result<Box<dyn ExecutionBackend>, RunnerError> {
    let sealed = config.mode == "sealed_local";

    match config.execution_backend_preference.as_str() {
        "host" => {
            if sealed && !config.sealed_allow_host_backend {
                return Err(RunnerError::SealedModeUnsupported {
                    runtime: "host backend requested in sealed_local mode".into(),
                });
            }
            if sealed {
                tracing::warn!("sealed_local mode with host backend — no network isolation");
            }
            Ok(Box::new(HostBackend::new(config)))
        }
        "container" => {
            #[cfg(feature = "container")]
            {
                ContainerBackend::new(config)
                    .map(|backend| Box::new(backend) as Box<dyn ExecutionBackend>)
            }
            #[cfg(not(feature = "container"))]
            {
                Err(RunnerError::NoContainerRuntime)
            }
        }
        _ => {
            #[cfg(feature = "container")]
            {
                if let Ok(backend) = ContainerBackend::new(config) {
                    return Ok(Box::new(backend));
                }
            }

            if sealed && !config.sealed_allow_host_backend {
                return Err(RunnerError::SealedModeUnsupported {
                    runtime: "container unavailable and host fallback not allowed in sealed mode"
                        .into(),
                });
            }
            if sealed {
                tracing::warn!(
                    "sealed_local: container unavailable, falling back to host — isolation not guaranteed"
                );
            }
            Ok(Box::new(HostBackend::new(config)))
        }
    }
}

#[cfg(test)]
mod wave1_tests {
    use super::*;

    fn config() -> BackendConfig {
        BackendConfig {
            mode: "local".into(),
            execution_backend_preference: "host".into(),
            container_runtime_preference: "docker".into(),
            sealed_allow_host_backend: false,
            rust_image: "rust:1.75".into(),
            command_timeout_secs: 30,
            memory_limit: "1g".into(),
            cpu_limit: "1.0".into(),
        }
    }

    fn output(stdout: &str, stderr: &str, exit_code: i32, duration_ms: u64) -> CommandOutput {
        CommandOutput {
            stdout: stdout.into(),
            stderr: stderr.into(),
            exit_code,
            duration_ms,
        }
    }

    #[test]
    fn check_result_all_pass_requires_every_check() {
        let result = CheckResult {
            fmt_pass: true,
            clippy_pass: true,
            test_pass: true,
            fmt_output: ParsedCheckOutput::default(),
            clippy_output: ParsedCheckOutput::default(),
            test_output: ParsedCheckOutput::default(),
            total_duration_ms: 0,
        };
        assert!(result.all_pass());

        let failing = CheckResult {
            test_pass: false,
            ..result
        };
        assert!(!failing.all_pass());
    }

    #[test]
    fn host_backend_collect_logs_preserves_outputs_and_timings() {
        let backend = HostBackend::new(&config());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();

        let logs = runtime
            .block_on(backend.collect_logs(
                &output("fmt ok", "", 0, 12),
                &output("", "clippy warn", 1, 34),
                &output("tests", "", 0, 56),
            ))
            .unwrap();

        assert_eq!(logs.fmt_stdout, "fmt ok");
        assert_eq!(logs.clippy_stderr, "clippy warn");
        assert_eq!(logs.timings.fmt_ms, 12);
        assert_eq!(logs.timings.clippy_ms, 34);
        assert_eq!(logs.timings.test_ms, 56);
    }

    #[test]
    fn select_backend_rejects_unapproved_host_fallback_in_sealed_mode() {
        let mut cfg = config();
        cfg.mode = "sealed_local".into();
        cfg.execution_backend_preference = "host".into();

        let err = select_backend(&cfg).err().unwrap();
        assert!(matches!(err, RunnerError::SealedModeUnsupported { .. }));
    }

    #[test]
    #[ignore = "environment-dependent: fails when docker/podman is available because auto→container succeeds before host fallback"]
    fn select_backend_falls_back_to_host_when_allowed() {
        let mut cfg = config();
        cfg.mode = "sealed_local".into();
        cfg.execution_backend_preference = "auto".into();
        cfg.sealed_allow_host_backend = true;
        // Use a runtime that definitely won't exist so the container path fails
        // and we reliably exercise the host-fallback path (the thing this test verifies)
        cfg.container_runtime_preference = "nonexistent_runtime".into();

        let backend = select_backend(&cfg).unwrap();
        assert_eq!(backend.kind(), ExecutionBackendKind::Host);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn sample_config() -> BackendConfig {
        BackendConfig {
            mode: "local".into(),
            execution_backend_preference: "host".into(),
            container_runtime_preference: "auto".into(),
            sealed_allow_host_backend: false,
            rust_image: "rust:1.75".into(),
            command_timeout_secs: 30,
            memory_limit: "1g".into(),
            cpu_limit: "1.0".into(),
        }
    }

    fn sample_output(kind: CheckKind, exit_code: i32, duration_ms: u64) -> ParsedCheckOutput {
        ParsedCheckOutput {
            check_kind: kind,
            exit_code,
            effects: vec![],
            raw_stdout: format!("stdout-{duration_ms}"),
            raw_stderr: format!("stderr-{duration_ms}"),
        }
    }

    #[test]
    fn env_allowlist_accepts_safe_prefixes_and_rejects_unknowns() {
        assert!(is_env_allowed("PATH"));
        assert!(is_env_allowed("CARGO_HOME"));
        assert!(is_env_allowed("LC_ALL"));
        assert!(!is_env_allowed("AWS_SECRET_ACCESS_KEY"));
    }

    #[test]
    fn check_result_requires_all_checks_to_pass() {
        let all_pass = CheckResult {
            fmt_pass: true,
            clippy_pass: true,
            test_pass: true,
            fmt_output: sample_output(CheckKind::Fmt, 0, 10),
            clippy_output: sample_output(CheckKind::Clippy, 0, 20),
            test_output: sample_output(CheckKind::Test, 0, 30),
            total_duration_ms: 60,
        };
        assert!(all_pass.all_pass());

        let not_all_pass = CheckResult {
            clippy_pass: false,
            ..all_pass
        };
        assert!(!not_all_pass.all_pass());
    }

    #[test]
    fn select_backend_rejects_host_in_sealed_mode_without_opt_in() {
        let mut config = sample_config();
        config.mode = "sealed_local".into();

        let error = select_backend(&config).err().unwrap();
        assert!(matches!(error, RunnerError::SealedModeUnsupported { .. }));
    }

    #[test]
    fn select_backend_returns_host_when_allowed() {
        let mut config = sample_config();
        config.mode = "sealed_local".into();
        config.sealed_allow_host_backend = true;

        let backend = select_backend(&config).unwrap();
        assert_eq!(backend.kind(), ExecutionBackendKind::Host);
    }

    #[test]
    fn collect_logs_preserves_outputs_and_timings() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .unwrap();

        let config = sample_config();
        let backend = HostBackend::new(&config);
        let fmt = CommandOutput {
            stdout: "fmt out".into(),
            stderr: "fmt err".into(),
            exit_code: 0,
            duration_ms: 11,
        };
        let clippy = CommandOutput {
            stdout: "clippy out".into(),
            stderr: "clippy err".into(),
            exit_code: 0,
            duration_ms: 22,
        };
        let test = CommandOutput {
            stdout: "test out".into(),
            stderr: "test err".into(),
            exit_code: 1,
            duration_ms: 33,
        };

        let bundle = runtime
            .block_on(backend.collect_logs(&fmt, &clippy, &test))
            .unwrap();

        assert_eq!(bundle.fmt_stdout, "fmt out");
        assert_eq!(bundle.clippy_stderr, "clippy err");
        assert_eq!(bundle.test_stdout, "test out");
        assert_eq!(bundle.timings.fmt_ms, 11);
        assert_eq!(bundle.timings.clippy_ms, 22);
        assert_eq!(bundle.timings.test_ms, 33);
    }

    #[test]
    fn host_backend_run_command_times_out() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .unwrap();
        let config = sample_config();
        let backend = HostBackend::new(&config);
        let workspace = tempfile::tempdir().unwrap();

        let err = runtime
            .block_on(backend.run_command(workspace.path(), "sh", &["-c", "sleep 2"], &[], 1))
            .unwrap_err();

        assert!(matches!(
            err,
            RunnerError::CommandTimeout {
                timeout_secs: 1,
                ..
            }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn host_backend_timeout_kills_spawned_child_process_group() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .unwrap();
        let config = sample_config();
        let backend = HostBackend::new(&config);
        let workspace = tempfile::tempdir().unwrap();
        let child_pid_file = workspace.path().join("child.pid");
        let child_pid_file_arg = child_pid_file.display().to_string();

        let err = runtime
            .block_on(backend.run_command(
                workspace.path(),
                "sh",
                &[
                    "-c",
                    &format!(
                        "sleep 30 & child=$!; echo $child > \"{child_pid_file_arg}\"; wait $child"
                    ),
                ],
                &[],
                1,
            ))
            .unwrap_err();
        assert!(matches!(err, RunnerError::CommandTimeout { .. }));

        let child_pid: i32 = std::fs::read_to_string(&child_pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        std::thread::sleep(Duration::from_millis(150));

        let kill_result = check_runner_sys::process_exists(child_pid);
        let errno = std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or_default();
        // process_exists returns true if the process exists
        // After timeout, the process should be gone (doesn't exist)
        assert!(
            !kill_result && errno == libc::ESRCH,
            "timed-out child process should be gone, pid={child_pid}, kill_result={kill_result}, errno={errno}"
        );
    }
    #[test]
    fn host_backend_clears_disallowed_environment_variables() {
        const CHILD: &str = "CHECK_RUNNER_ENV_SCRUB_TEST_CHILD";
        const SECRET: &str = "AWS_SECRET_ACCESS_KEY";
        const SENTINEL: &str = "forbidden";
        const VERIFIED: &str = "host backend environment scrub verified";

        if std::env::var_os(CHILD).is_none() {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::host_backend_clears_disallowed_environment_variables",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env(SECRET, SENTINEL)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&child.stdout);
            assert!(
                child.status.success() && stdout.contains(VERIFIED),
                "environment scrub subprocess failed: {stdout}\n{}",
                String::from_utf8_lossy(&child.stderr)
            );
            return;
        }

        assert_eq!(std::env::var(SECRET).as_deref(), Ok(SENTINEL));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .unwrap();
        let config = sample_config();
        let backend = HostBackend::new(&config);
        let workspace = tempfile::tempdir().unwrap();

        let output = runtime
            .block_on(backend.run_command(
                workspace.path(),
                "sh",
                &["-c", "printf '%s' \"${AWS_SECRET_ACCESS_KEY:-missing}\""],
                &[],
                5,
            ))
            .unwrap();
        assert_eq!(output.stdout, "missing");
        println!("{VERIFIED}");
    }
}

/// R03 C3: `resolve_program_for_spawn` mirrors `execvp` PATH search so the
/// socket-free path can hand std an absolute program (keeping it on
/// `posix_spawn`, which needs no socket).
#[cfg(all(test, unix))]
mod resolve_program_tests {
    use super::{child_path_of, host_command, resolve_program_for_spawn};
    use std::ffi::OsStr;
    use std::os::unix::fs::PermissionsExt;

    fn tool(dir: &std::path::Path, name: &str, mode: u32) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn first_executable_entry_in_child_path_wins() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        tool(a.path(), "c3tool", 0o644); // not executable: skipped
        let want = tool(b.path(), "c3tool", 0o755);
        let path = std::env::join_paths([a.path(), b.path()]).unwrap();
        let got = resolve_program_for_spawn("c3tool", a.path(), Some(&path)).unwrap();
        assert_eq!(got, want);
    }

    #[test]
    fn unexecutable_only_match_is_eacces_and_no_match_is_enoent() {
        let a = tempfile::tempdir().unwrap();
        tool(a.path(), "c3tool", 0o644);
        let path = a.path().as_os_str();
        let denied = resolve_program_for_spawn("c3tool", a.path(), Some(path)).unwrap_err();
        assert_eq!(denied.raw_os_error(), Some(13));
        let missing = resolve_program_for_spawn("absent", a.path(), Some(path)).unwrap_err();
        assert_eq!(missing.raw_os_error(), Some(2));
    }

    #[test]
    fn directories_are_not_programs() {
        let a = tempfile::tempdir().unwrap();
        std::fs::create_dir(a.path().join("c3tool")).unwrap();
        let err =
            resolve_program_for_spawn("c3tool", a.path(), Some(a.path().as_os_str())).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(2));
    }

    #[test]
    fn empty_and_relative_entries_resolve_against_the_child_cwd() {
        let cwd = tempfile::tempdir().unwrap();
        std::fs::create_dir(cwd.path().join("bin")).unwrap();
        let rel = tool(&cwd.path().join("bin"), "reltool", 0o755);
        let here = tool(cwd.path(), "heretool", 0o755);
        let path = OsStr::new("bin::/nonexistent-c3");
        assert_eq!(
            resolve_program_for_spawn("reltool", cwd.path(), Some(path)).unwrap(),
            rel
        );
        assert_eq!(
            resolve_program_for_spawn("heretool", cwd.path(), Some(path)).unwrap(),
            here
        );
    }

    #[test]
    fn slash_programs_and_absent_child_path_are_unchanged() {
        let a = tempfile::tempdir().unwrap();
        let p = a.path().as_os_str();
        assert_eq!(
            resolve_program_for_spawn("./x", a.path(), Some(p)).unwrap(),
            std::path::PathBuf::from("./x")
        );
        assert_eq!(
            resolve_program_for_spawn("/bin/sh", a.path(), Some(p)).unwrap(),
            std::path::PathBuf::from("/bin/sh")
        );
        assert_eq!(
            resolve_program_for_spawn("sh", a.path(), None).unwrap(),
            std::path::PathBuf::from("sh")
        );
    }

    #[test]
    fn child_path_is_read_from_the_built_command_and_caller_env_overrides() {
        let a = tempfile::tempdir().unwrap();
        let built = host_command(a.path(), "sh", &[], &[("PATH", "/c3/override")]);
        assert_eq!(
            child_path_of(&built).as_deref(),
            Some(OsStr::new("/c3/override"))
        );
    }
}

#[cfg(all(test, feature = "container"))]
mod container_arg_tests {
    use super::*;

    fn backend() -> ContainerBackend {
        ContainerBackend {
            runtime: ContainerRuntime::Docker,
            rust_image: "rust:1.75".to_string(),
            timeout_secs: 30,
            sealed: true,
            memory_limit: "1g".to_string(),
            cpu_limit: "1.0".to_string(),
        }
    }

    #[test]
    fn container_run_args_preserve_argv_verbatim() {
        let temp = tempfile::tempdir().unwrap();
        let args_to_pass = ["a b", "", "x; touch /tmp/pwned", "q'y", "$HOME"];
        let built = backend()
            .build_run_args(temp.path(), "cargo", &args_to_pass, &[])
            .unwrap();
        let tail = &built[built.len() - 5 - args_to_pass.len()..];
        let head: Vec<&str> = tail[0..4].iter().map(String::as_str).collect();
        assert_eq!(head, vec!["sh", "-c", "exec \"$@\"", "sh"]);
        assert_eq!(tail[4], "cargo");
        let passed: Vec<&str> = tail[5..].iter().map(String::as_str).collect();
        assert_eq!(passed, args_to_pass.to_vec());
        assert!(built.iter().all(|item| !item.contains("cargo a b")));
    }
}
