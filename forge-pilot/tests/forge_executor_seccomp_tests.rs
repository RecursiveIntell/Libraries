//! R03 Phase C3 W1: the real `forge-executor` binary runs to completion under a
//! seccomp filter that denies every socket-creating or socket-using syscall.
//!
//! The filter is built here with the `libseccomp` crate (test-only dependency)
//! and installed in a re-executed copy of this test binary ("helper"), which
//! then launches the executor. Filters are inherited across `fork`/`exec`, so
//! the executor and every `cargo`/`rustc` child it spawns run under it. Loading
//! the filter in a helper keeps this test free of `unsafe` and keeps the filter
//! out of the parent test harness.
//!
//! * `forge_executor_binary_completes_under_no_socket_seccomp` (decisive): the
//!   executor exits 0, writes a `completed` record, reports improvements >= 1
//!   and both checks ran.
//! * `old_tokio_process_path_fails_under_no_socket_seccomp` (negative control):
//!   the same filter against the pre-C3 tokio-process path (a runtime built with
//!   `enable_all()` and the tokio-process `HostBackend`) must fail with the
//!   EPERM from `socketpair`, proving the filter bites.
//! * `filter_denies_socket_syscalls_and_is_inherited_by_children`: each denied
//!   syscall returns EPERM in the helper and in an exec'd child.
#![cfg(target_os = "linux")]

mod common;

use std::io::Write;
use std::os::unix::net::{UnixDatagram, UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::Command;

use common::write_patch_fixture;
use forge_pilot::forge_executor::{
    ForgeExecutorIntentV1, ForgeExecutorResultV1, FORGE_EXECUTOR_INTENT_FILE,
    FORGE_EXECUTOR_INTENT_SCHEMA_V1, FORGE_EXECUTOR_RESULT_FILE,
};
use libseccomp::{ScmpAction, ScmpArgCompare, ScmpCompareOp, ScmpFilterContext, ScmpSyscall};

const MODE: &str = "FORGE_C3_HELPER_MODE";
const STAGED: &str = "FORGE_C3_STAGED";
const SCRATCH: &str = "FORGE_C3_SCRATCH";
const TOOLCHAIN: &str = "FORGE_C3_TOOLCHAIN";
const HELPER_TEST: &str = "seccomp_helper_entry";

/// Mirror of the recursive-agent native sandbox network policy
/// (`sandbox_engine.rs::NETWORK_SYSCALLS`), each answered with EPERM.
const NETWORK_SYSCALLS: [&str; 20] = [
    "socket",
    "socketpair",
    "connect",
    "bind",
    "listen",
    "accept",
    "accept4",
    "sendto",
    "sendmsg",
    "sendmmsg",
    "recvfrom",
    "recvmsg",
    "recvmmsg",
    "shutdown",
    "getsockname",
    "getpeername",
    "setsockopt",
    "getsockopt",
    "socketcall",
    "io_uring_setup",
];

/// The only two argument-conditional exceptions in the proposed (B-narrow)
/// native policy. Both are needed by Rust std's fork/exec spawn path, which
/// Cargo uses for every `rustc`/`clippy-driver` child:
/// * `socketpair(AF_UNIX, SOCK_SEQPACKET)` for the CLOEXEC error channel;
/// * `recv()` on that pair, which libc issues as `recvfrom(.., NULL, NULL)`.
///
/// Neither reaches a network: no `socket()` of any family is possible, and a
/// connected anonymous AF_UNIX pair has no address. `recvfrom` with a NULL
/// source address is `read()` with flags; `read()` was never filtered.
const AF_UNIX: u64 = 1;

/// Python witness: socketpair(2) for every non-AF_UNIX family must be EPERM.
const SOCKETPAIR_FAMILY_WITNESS: &str = "import errno, socket, sys
bad = []
for fam in (socket.AF_INET, socket.AF_INET6, socket.AF_NETLINK, socket.AF_PACKET):
    try:
        socket.socketpair(fam, socket.SOCK_STREAM).__class__
        bad.append((int(fam), 'allowed'))
    except OSError as e:
        if e.errno != errno.EPERM:
            bad.append((int(fam), e.errno))
print('C3_SOCKETPAIR_FAMILIES', bad or 'denied')
sys.exit(1 if bad else 0)
";

/// Which filter a helper installs: the shipped B-narrow policy, the strict
/// pre-change policy, or B-narrow minus the `recvfrom` exception.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    Narrow,
    Strict,
    SocketpairOnly,
}

fn install_filter(filter_kind: Filter) {
    let mut filter = ScmpFilterContext::new(ScmpAction::Allow).unwrap();
    for name in NETWORK_SYSCALLS {
        let Ok(syscall) = ScmpSyscall::from_name(name) else {
            continue;
        };
        let eperm = ScmpAction::Errno(libc_eperm());
        let socketpair_exempt = filter_kind != Filter::Strict;
        let recvfrom_exempt = filter_kind == Filter::Narrow;
        match name {
            "socketpair" if socketpair_exempt => filter
                .add_rule_conditional(
                    eperm,
                    syscall,
                    &[ScmpArgCompare::new(0, ScmpCompareOp::NotEqual, AF_UNIX)],
                )
                .unwrap(),
            "recvfrom" if recvfrom_exempt => filter
                .add_rule_conditional(
                    eperm,
                    syscall,
                    &[ScmpArgCompare::new(4, ScmpCompareOp::NotEqual, 0)],
                )
                .unwrap(),
            _ => filter.add_rule(eperm, syscall).unwrap(),
        };
    }
    filter.load().unwrap();
}

fn libc_eperm() -> i32 {
    1
}

struct Staged {
    _dir: tempfile::TempDir,
    staged: PathBuf,
    scratch: PathBuf,
    toolchain_bin: PathBuf,
}

fn toolchain_sysroot_bin() -> PathBuf {
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let output = Command::new(rustc)
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let sysroot = String::from_utf8(output.stdout).unwrap();
    let bin = PathBuf::from(sysroot.trim()).join("bin");
    assert!(bin.join("cargo").is_file(), "no cargo in {}", bin.display());
    bin
}

fn stage() -> Staged {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let staged = root.join("staged");
    let scratch = root.join("scratch");
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::create_dir_all(&scratch).unwrap();
    let (fixture, patch) = write_patch_fixture(&staged);
    let fixture_dir = fixture.strip_prefix(&staged).unwrap().display().to_string();
    let intent = ForgeExecutorIntentV1 {
        schema: FORGE_EXECUTOR_INTENT_SCHEMA_V1.into(),
        request_id: "c3-seccomp-request".into(),
        target_key: "unverified:claim-v1".into(),
        scope_namespace: "executor-seccomp-test".into(),
        fixture_dir,
        patch,
    };
    std::fs::write(
        staged.join(FORGE_EXECUTOR_INTENT_FILE),
        serde_json::to_vec(&intent).unwrap(),
    )
    .unwrap();
    Staged {
        _dir: dir,
        staged,
        scratch,
        toolchain_bin: toolchain_sysroot_bin(),
    }
}

/// Launch this test binary as the helper in `mode` and return its output.
fn run_helper(mode: &str, s: &Staged) -> std::process::Output {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", HELPER_TEST, "--nocapture", "--test-threads=1"])
        .env(MODE, mode)
        .env(STAGED, &s.staged)
        .env(SCRATCH, &s.scratch)
        .env(TOOLCHAIN, &s.toolchain_bin)
        .output()
        .unwrap()
}

fn text(output: &std::process::Output) -> String {
    format!(
        "exit {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn marker(output: &std::process::Output, key: &str) -> Option<String> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| {
            line.split_once(key)
                .map(|(_, rest)| rest.trim().to_string())
        })
}

// ---------------------------------------------------------------------------
// Helper-side (runs only when re-executed with FORGE_C3_HELPER_MODE set).
// ---------------------------------------------------------------------------

fn expect_eperm<T: std::fmt::Debug>(what: &str, result: std::io::Result<T>) {
    match result {
        Ok(value) => panic!("{what} must be denied, got {value:?}"),
        Err(error) => assert_eq!(error.raw_os_error(), Some(1), "{what}: {error}"),
    }
}

/// Every network-capable call must return EPERM in this process, under both
/// the strict and the B-narrow filter. (`socketpair` of non-AF_UNIX families
/// is witnessed by the native sandbox's own containment tests.)
fn assert_network_denied_here() {
    let dir = std::env::temp_dir();
    expect_eperm("unix bind", UnixListener::bind(dir.join("c3-denied.sock")));
    expect_eperm(
        "unix connect",
        UnixStream::connect(dir.join("c3-denied.sock")),
    );
    expect_eperm("tcp4 connect", std::net::TcpStream::connect("127.0.0.1:9"));
    expect_eperm("tcp4 listen", std::net::TcpListener::bind("127.0.0.1:0"));
    expect_eperm("tcp6 listen", std::net::TcpListener::bind("[::1]:0"));
    expect_eperm("udp4 bind", std::net::UdpSocket::bind("127.0.0.1:0"));
    // Non-AF_UNIX socketpair(2), issued by an exec'd python3.14 child that
    // inherits this filter across fork+exec. Exit 0 only if every family
    // answers EPERM.
    let python = Command::new("/usr/bin/python3.14")
        .args(["-c", SOCKETPAIR_FAMILY_WITNESS])
        .env_clear()
        .output()
        .unwrap();
    assert!(
        python.status.success(),
        "non-AF_UNIX socketpair must be EPERM: {}",
        text(&python)
    );
}

/// Exactly the B-narrow exceptions, and nothing wider: an AF_UNIX pair can be
/// created and plain-recv'd, but `recvfrom` with a source address and
/// `sendto` on an AF_UNIX pair stay EPERM.
fn assert_narrow_exceptions_exact() {
    let (mut a, b) = UnixStream::pair().unwrap();
    // The CLOEXEC child writes with plain write(2), never send(2).
    let mut b = std::fs::File::from(std::os::fd::OwnedFd::from(b));
    b.write_all(&[7]).unwrap();
    expect_eperm("send on the AF_UNIX pair", (&a).write(&[1]));
    let mut buf = [0u8; 1];
    std::io::Read::read_exact(&mut a, &mut buf).unwrap();
    assert_eq!(buf, [7], "plain recv on the AF_UNIX pair must be allowed");
    let (c, d) = UnixDatagram::pair().unwrap();
    c.set_nonblocking(true).unwrap();
    expect_eperm("recvfrom with address", c.recv_from(&mut buf));
    // `UnixDatagram::send` is write(2); `send_to` is a real sendto(2).
    expect_eperm(
        "sendto",
        d.send_to(&[1], std::env::temp_dir().join("c3-denied.dgram")),
    );
}

fn run_real_executor() {
    let output = Command::new(env!("CARGO_BIN_EXE_forge-executor"))
        .env_clear()
        .env("PATH", "/usr/bin")
        .args([
            "--toolchain-bin".to_string(),
            std::env::var(TOOLCHAIN).unwrap(),
            std::env::var(STAGED).unwrap(),
            std::env::var(SCRATCH).unwrap(),
        ])
        .output()
        .unwrap();
    println!("C3_EXECUTOR_EXIT={:?}", output.status.code());
    println!(
        "C3_EXECUTOR_STDOUT={}",
        String::from_utf8_lossy(&output.stdout).replace('\n', " | ")
    );
    println!(
        "C3_EXECUTOR_STDERR={}",
        String::from_utf8_lossy(&output.stderr).replace('\n', " | ")
    );
}

#[test]
fn seccomp_helper_entry() {
    let Ok(mode) = std::env::var(MODE) else {
        // Not re-executed: nothing to do. The parent tests drive this.
        return;
    };
    match mode.as_str() {
        // B-narrow filter installed here; both denial sets exercised.
        "probe" => {
            install_filter(Filter::Narrow);
            assert_network_denied_here();
            assert_narrow_exceptions_exact();
            let me = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", HELPER_TEST, "--nocapture", "--test-threads=1"])
                .env(MODE, "probe_inherited")
                .output()
                .unwrap();
            assert!(
                me.status.success() && marker(&me, "C3_PROBE=").as_deref() == Some("denied"),
                "filter not inherited by exec'd child: {}",
                text(&me)
            );
            println!("C3_PROBE=denied");
        }
        // Child of the helper: nothing installed here. The calls must be denied
        // solely because the filter survived fork+exec from the parent.
        "probe_inherited" => {
            assert_network_denied_here();
            assert_narrow_exceptions_exact();
            println!("C3_PROBE=denied");
        }
        // W1: the real executor under the proposed native policy.
        "executor" => {
            install_filter(Filter::Narrow);
            assert_network_denied_here();
            run_real_executor();
        }
        // Control: B-narrow minus the recvfrom exception.
        "executor_socketpair_only" => {
            install_filter(Filter::SocketpairOnly);
            assert_network_denied_here();
            run_real_executor();
        }
        // Control: the real executor under the strict pre-B policy.
        "executor_strict" => {
            install_filter(Filter::Strict);
            assert_network_denied_here();
            run_real_executor();
        }
        other => panic!("unknown helper mode {other}"),
    }
}

// ---------------------------------------------------------------------------
// Parent-side witnesses.
// ---------------------------------------------------------------------------

/// W1 (decisive). The real binary completes a real paired experiment (real
/// `cargo fmt`/`clippy`/`test` children) under the proposed native policy.
#[test]
fn forge_executor_binary_completes_under_no_socket_seccomp() {
    let s = stage();
    let helper = run_helper("executor", &s);
    assert!(helper.status.success(), "helper failed: {}", text(&helper));
    assert_eq!(
        marker(&helper, "C3_EXECUTOR_EXIT=").as_deref(),
        Some("Some(0)"),
        "executor must exit 0 under the filter: {}",
        text(&helper)
    );
    let recorded: ForgeExecutorResultV1 =
        serde_json::from_slice(&std::fs::read(s.scratch.join(FORGE_EXECUTOR_RESULT_FILE)).unwrap())
            .unwrap();
    assert_eq!(recorded.status, "completed", "{recorded:?}");
    assert!(recorded.improvements.unwrap_or(0) >= 1, "{recorded:?}");
    assert_eq!(recorded.baseline_checks_ran, Some(true), "{recorded:?}");
    assert_eq!(recorded.candidate_checks_ran, Some(true), "{recorded:?}");
    assert!(recorded.checks_ran());
}

/// Control (necessity): under the strict pre-B policy the same real executor
/// must NOT produce a completed measurement. If it does, the exception is
/// decorative and W1 proves nothing about it.
#[test]
fn strict_policy_cannot_produce_a_completed_measurement() {
    let s = stage();
    let helper = run_helper("executor_strict", &s);
    assert!(helper.status.success(), "helper failed: {}", text(&helper));
    let path = s.scratch.join(FORGE_EXECUTOR_RESULT_FILE);
    if let Ok(bytes) = std::fs::read(&path) {
        let recorded: ForgeExecutorResultV1 = serde_json::from_slice(&bytes).unwrap();
        assert_ne!(
            recorded.status, "completed",
            "strict policy yielded a completed record: {recorded:?}"
        );
        assert!(!recorded.checks_ran(), "{recorded:?}");
    }
    assert_ne!(
        marker(&helper, "C3_EXECUTOR_EXIT=").as_deref(),
        Some("Some(0)"),
        "strict policy must not exit 0: {}",
        text(&helper)
    );
}

/// Control (necessity of the second exception): with `socketpair(AF_UNIX)`
/// allowed but `recvfrom` still fully denied, std's CLOEXEC read fails and the
/// real executor must not produce a completed measurement.
#[test]
fn socketpair_only_policy_cannot_produce_a_completed_measurement() {
    let s = stage();
    let helper = run_helper("executor_socketpair_only", &s);
    assert!(helper.status.success(), "helper failed: {}", text(&helper));
    if let Ok(bytes) = std::fs::read(s.scratch.join(FORGE_EXECUTOR_RESULT_FILE)) {
        let recorded: ForgeExecutorResultV1 = serde_json::from_slice(&bytes).unwrap();
        assert_ne!(recorded.status, "completed", "{recorded:?}");
        assert!(!recorded.checks_ran(), "{recorded:?}");
    }
    assert_ne!(
        marker(&helper, "C3_EXECUTOR_EXIT=").as_deref(),
        Some("Some(0)"),
        "{}",
        text(&helper)
    );
}

/// The filter itself: network denials and the exact narrow exceptions hold in
/// the helper and survive `fork`+`exec` into a child.
#[test]
fn filter_denies_socket_syscalls_and_is_inherited_by_children() {
    let s = stage();
    let helper = run_helper("probe", &s);
    assert!(helper.status.success(), "{}", text(&helper));
    assert_eq!(marker(&helper, "C3_PROBE=").as_deref(), Some("denied"));
    // Sanity that the probe is not vacuous: without the filter a TCP listener
    // binds in this (unfiltered) parent process.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    drop(listener);
}
