//! `forge-executor`: R03 Forge executor entry. See `forge_pilot::forge_executor`
//! for the authority boundary. Exit codes: 0 completed (record written),
//! 1 experiment failed (`failed` record written), 2 refused before any effect
//! (usage/intent/fixture/toolchain preflight/replay), 3 an effect may have
//! occurred and the result is untrustworthy (record write failed).

use forge_pilot::forge_executor::{
    child_environment, execute, parse_args, ForgeExecutorArgs, CHILD_ENVIRONMENT_KEYS,
};

/// Close the process environment: drop every inherited variable, then set the
/// fixed set. Runs before any thread exists (the async runtime is built after).
/// Edition 2021: `set_var`/`remove_var` are safe calls.
fn close_environment(parsed: &ForgeExecutorArgs) {
    let inherited: Vec<_> = std::env::vars_os().map(|(key, _)| key).collect();
    for key in inherited {
        std::env::remove_var(key);
    }
    for (key, value) in child_environment(parsed) {
        debug_assert!(CHILD_ENVIRONMENT_KEYS.contains(&key.as_str()));
        std::env::set_var(key, value);
    }
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let parsed = match parse_args(&args) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("forge-executor: {error}");
            return std::process::ExitCode::from(2);
        }
    };
    close_environment(&parsed);
    // Only the time driver. No `enable_all`: the signal and process drivers
    // create a `socketpair`, which the native sandbox's seccomp filter denies.
    // Child processes use the socket-free host path (`std::process` plus the
    // blocking pool), so neither driver is needed.
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("forge-executor: runtime: {error}");
            return std::process::ExitCode::from(2);
        }
    };
    match runtime.block_on(execute(&parsed)) {
        Ok(result) => {
            println!("forge-executor: {} {}", result.status, result.request_id);
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("forge-executor: {error}");
            std::process::ExitCode::from(error.exit_code())
        }
    }
}
