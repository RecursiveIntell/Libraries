//! R03 Phase C3 W2 and parity: the socket-free host command path
//! (`HostBackend::new_socket_free`) keeps `HostBackend`'s semantics: env, cwd,
//! output, exit code, timeout classification, whole-process-group kill on
//! timeout and on cancellation.
//!
//! The runtimes here enable **no** I/O, signal or process driver (the
//! cancellation test adds only the time driver for its own polling), so a pass
//! also shows the path does not depend on those drivers.
#![cfg(target_os = "linux")]

use std::path::Path;
use std::time::{Duration, Instant};

use check_runner::{BackendConfig, ExecutionBackend, HostBackend, RunnerError};

fn config(timeout: u64) -> BackendConfig {
    BackendConfig {
        mode: "standard".into(),
        execution_backend_preference: "host".into(),
        container_runtime_preference: "auto".into(),
        sealed_allow_host_backend: false,
        rust_image: "unused".into(),
        command_timeout_secs: timeout,
        memory_limit: "256m".into(),
        cpu_limit: "1".into(),
    }
}

/// No drivers at all: only the scheduler and the blocking pool.
fn bare_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
}

fn live(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|text| {
            text.rsplit_once(") ")
                .map(|(_, rest)| rest.starts_with('Z'))
        })
        .is_some_and(|zombie| !zombie)
}

fn pgrp_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.rsplit_once(") ")?.1;
    rest.split_whitespace().nth(2)?.parse().ok()
}

fn wait_for_pids(ready: &Path) -> Vec<u32> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(text) = std::fs::read_to_string(ready) {
            if text.split_whitespace().count() == 2 {
                return text
                    .split_whitespace()
                    .map(|value| value.parse().unwrap())
                    .collect();
            }
        }
        assert!(Instant::now() < deadline, "fixture never became ready");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_dead(pid: u32, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    while live(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    !live(pid)
}

const FIXTURE: &str = "sleep 30 & child=$!; printf '%s %s' $$ $child > ready; wait";

#[test]
fn socket_free_backend_reports_itself_and_default_is_unchanged() {
    assert!(HostBackend::new_socket_free(&config(5)).is_socket_free());
    assert!(!HostBackend::new(&config(5)).is_socket_free());
}

#[test]
fn socket_free_captures_stdout_stderr_exit_code_and_cwd() {
    let backend = HostBackend::new_socket_free(&config(30));
    let dir = tempfile::tempdir().unwrap();
    let canonical = dir.path().canonicalize().unwrap();
    let output = bare_runtime()
        .block_on(backend.run_command(
            &canonical,
            "sh",
            &[
                "-c",
                "pwd; echo err >&2; printf '%s' \"$X_OVERRIDE\"; exit 7",
            ],
            &[("X_OVERRIDE", "caller-env")],
            10,
        ))
        .unwrap();
    assert_eq!(output.exit_code, 7);
    assert_eq!(
        output.stdout,
        format!("{}\ncaller-env", canonical.display())
    );
    assert_eq!(output.stderr, "err\n");
}

#[test]
fn socket_free_captures_large_output_on_both_pipes_without_deadlock() {
    let backend = HostBackend::new_socket_free(&config(30));
    let dir = tempfile::tempdir().unwrap();
    // Well beyond a 64 KiB pipe buffer on each stream.
    let output = bare_runtime()
        .block_on(backend.run_command(
            dir.path(),
            "sh",
            &[
                "-c",
                "head -c 300000 /dev/zero | tr '\\0' a; head -c 300000 /dev/zero | tr '\\0' b >&2",
            ],
            &[],
            20,
        ))
        .unwrap();
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout.len(), 300_000);
    assert_eq!(output.stderr.len(), 300_000);
}

#[test]
fn socket_free_signal_death_maps_to_minus_one_like_host_backend() {
    let dir = tempfile::tempdir().unwrap();
    let script = ["-c", "kill -9 $$"];
    let tokio_path = bare_runtime_with_all()
        .block_on(HostBackend::new(&config(30)).run_command(dir.path(), "sh", &script, &[], 10))
        .unwrap();
    let socket_free = bare_runtime()
        .block_on(HostBackend::new_socket_free(&config(30)).run_command(
            dir.path(),
            "sh",
            &script,
            &[],
            10,
        ))
        .unwrap();
    assert_eq!(tokio_path.exit_code, -1);
    assert_eq!(socket_free.exit_code, tokio_path.exit_code);
}

fn bare_runtime_with_all() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn socket_free_spawn_failure_shape_matches_host_backend() {
    let dir = tempfile::tempdir().unwrap();
    let missing = "definitely-not-a-real-program-c3";
    let socket_free = bare_runtime()
        .block_on(HostBackend::new_socket_free(&config(5)).run_command(
            dir.path(),
            missing,
            &[],
            &[],
            2,
        ))
        .unwrap_err();
    let tokio_path = bare_runtime_with_all()
        .block_on(HostBackend::new(&config(5)).run_command(dir.path(), missing, &[], &[], 2))
        .unwrap_err();
    match (&socket_free, &tokio_path) {
        (RunnerError::Other(a), RunnerError::Other(b)) => {
            assert!(a.starts_with(&format!("failed to spawn {missing}:")), "{a}");
            assert_eq!(a, b);
        }
        other => panic!("unexpected error shapes: {other:?}"),
    }
}

/// `timeout_secs == 0` falls back to the configured timeout, as in HostBackend.
#[test]
fn socket_free_zero_timeout_uses_configured_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let error = bare_runtime()
        .block_on(HostBackend::new_socket_free(&config(1)).run_command(
            dir.path(),
            "sh",
            &["-c", "sleep 10"],
            &[],
            0,
        ))
        .unwrap_err();
    assert!(
        matches!(
            error,
            RunnerError::CommandTimeout {
                timeout_secs: 1,
                ..
            }
        ),
        "{error:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// Child environment is cleared and re-copied from the allow-list: a secret
/// in the parent environment must not reach the child, also when its name starts
/// like an allowed one. Run in a re-executed
/// copy of this binary so the parent environment is controlled.
#[test]
fn socket_free_clears_disallowed_environment_variables() {
    const CHILD: &str = "CHECK_RUNNER_C3_ENV_CHILD";
    const SECRET: &str = "AWS_SECRET_ACCESS_KEY";
    const VERIFIED: &str = "socket-free environment scrub verified";
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "socket_free_clears_disallowed_environment_variables",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env(SECRET, "forbidden")
            .env("CARGO_REGISTRY_TOKEN", "forbidden")
            .env("CARGO_HOME", "/allowed/by/policy")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && stdout.contains(VERIFIED),
            "{stdout}\n{}",
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }
    assert_eq!(std::env::var(SECRET).as_deref(), Ok("forbidden"));
    let dir = tempfile::tempdir().unwrap();
    let output = bare_runtime()
        .block_on(HostBackend::new_socket_free(&config(30)).run_command(
            dir.path(),
            "sh",
            &[
                "-c",
                "printf '%s|%s|%s|%s' \"${AWS_SECRET_ACCESS_KEY:-missing}${CARGO_REGISTRY_TOKEN:-}\" \"${CARGO_HOME:-none}\" \"$CARGO_TERM_COLOR\" \"$RUST_BACKTRACE\"",
            ],
            &[],
            5,
        ))
        .unwrap();
    assert_eq!(output.stdout, "missing|/allowed/by/policy|never|0");
    println!("{VERIFIED}");
}

/// W2 (timeout): the deadline fires without any timer/signal driver and kills
/// the whole group, including the backgrounded descendant.
#[test]
fn socket_free_timeout_classifies_and_kills_whole_process_group() {
    let backend = HostBackend::new_socket_free(&config(30));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_path_buf();
    let started = Instant::now();
    let error = bare_runtime()
        .block_on(backend.run_command(&path, "sh", &["-c", FIXTURE], &[], 1))
        .unwrap_err();
    assert!(
        matches!(
            error,
            RunnerError::CommandTimeout {
                timeout_secs: 1,
                ..
            }
        ),
        "{error:?}"
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(900) && elapsed < Duration::from_secs(6),
        "timeout fired at {elapsed:?}"
    );
    let pids = wait_for_pids(&path.join("ready"));
    let (leader, descendant) = (pids[0], pids[1]);
    assert!(
        wait_dead(descendant, Duration::from_secs(2)),
        "timed-out descendant {descendant} survived (leader {leader}, pgrp {:?})",
        pgrp_of(descendant)
    );
    assert!(wait_dead(leader, Duration::from_secs(2)));
}

/// W2 (cancellation): aborting the future kills the owned group, including the
/// descendant. Same fixture as the tokio-path `cancellation_tests.rs`.
#[test]
fn socket_free_cancellation_stops_owned_host_descendant() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let ready = path.join("ready");
        let backend = HostBackend::new_socket_free(&config(20));
        let task = tokio::spawn(async move {
            backend
                .run_command(&path, "sh", &["-c", FIXTURE], &[], 20)
                .await
        });
        let pids = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(text) = std::fs::read_to_string(&ready) {
                    if text.split_whitespace().count() == 2 {
                        break text;
                    }
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let pids: Vec<u32> = pids
            .split_whitespace()
            .map(|value| value.parse().unwrap())
            .collect();
        let (leader, descendant) = (pids[0], pids[1]);
        assert_eq!(pgrp_of(descendant), Some(leader), "own process group");
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while live(descendant) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let escaped = live(descendant);
        if escaped {
            // Do not leave the fixture's 30s sleeper; only its own group.
            assert_eq!(pgrp_of(descendant), Some(leader));
            check_runner_sys::kill_process_group(leader as i32);
        }
        assert!(
            !escaped,
            "cancelled socket-free command left its owned descendant alive"
        );
        // The kill is delivered by the supervisor thread after the abort, so
        // the leader's exit is observed with the same bounded wait as the
        // descendant and the timeout witness (`wait_dead`), not instantly.
        assert!(
            wait_dead(leader, Duration::from_secs(2)),
            "cancelled leader still running"
        );
    });
}

/// Dropping the run future from a `select!`-style race (not just task abort)
/// also kills the group.
#[test]
fn socket_free_dropped_future_stops_owned_host_descendant() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    runtime.block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let backend = HostBackend::new_socket_free(&config(20));
        let run = backend.run_command(&path, "sh", &["-c", FIXTURE], &[], 20);
        // Winning side: the cancellation after the fixture is ready.
        let ready = path.join("ready");
        let winner = tokio::time::timeout(Duration::from_millis(600), run).await;
        assert!(winner.is_err(), "run must still be in flight when dropped");
        let pids = wait_for_pids(&ready);
        assert!(
            wait_dead(pids[1], Duration::from_secs(2)),
            "descendant survived future drop"
        );
        assert!(wait_dead(pids[0], Duration::from_secs(2)));
    });
}

/// R03 C3 regression: a bare program name with a caller-set `PATH` must not
/// push std onto fork/exec (whose Linux implementation opens a
/// `socketpair`). Runs the socket-free backend in a re-executed helper under
/// a filter that denies every socket-creating/using syscall with EPERM.
#[test]
fn socket_free_bare_program_with_child_path_runs_under_no_socket_seccomp() {
    use libseccomp::{ScmpAction, ScmpFilterContext, ScmpSyscall};
    const CHILD: &str = "CHECK_RUNNER_C3_SECCOMP_CHILD";
    const VERIFIED: &str = "socket-free bare program ran under no-socket seccomp";
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "socket_free_bare_program_with_child_path_runs_under_no_socket_seccomp",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && stdout.contains(VERIFIED),
            "{stdout}\n{}",
            String::from_utf8_lossy(&child.stderr)
        );
        return;
    }
    let mut filter = ScmpFilterContext::new(ScmpAction::Allow).unwrap();
    for name in [
        "socket",
        "socketpair",
        "connect",
        "bind",
        "listen",
        "accept",
        "accept4",
    ] {
        filter
            .add_rule(ScmpAction::Errno(1), ScmpSyscall::from_name(name).unwrap())
            .unwrap();
    }
    filter.load().unwrap();
    // The filter bites in this process.
    let denied = std::os::unix::net::UnixStream::pair().unwrap_err();
    assert_eq!(denied.raw_os_error(), Some(1));
    let dir = tempfile::tempdir().unwrap();
    let output = bare_runtime()
        .block_on(HostBackend::new_socket_free(&config(30)).run_command(
            dir.path(),
            "sh",
            &["-c", "printf '%s' \"$0\""],
            &[("PATH", "/usr/bin:/bin")],
            10,
        ))
        .unwrap_or_else(|error| {
            panic!("bare program under caller PATH must spawn without a socket: {error:?}")
        });
    assert_eq!(output.exit_code, 0);
    // argv[0] is preserved as the bare name, as with execvp.
    assert_eq!(output.stdout, "sh");
    println!("{VERIFIED}");
}
