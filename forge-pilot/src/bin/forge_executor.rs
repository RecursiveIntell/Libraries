//! `forge-executor`: R03 Forge executor entry. See `forge_pilot::forge_executor`
//! for the authority boundary. Exit codes: 0 completed, 1 experiment failed
//! (result recorded), 2 refused before any effect (usage/intent/fixture/replay).

use forge_pilot::forge_executor::{child_environment, execute, parse_args, ForgeExecutorError};

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let parsed = match parse_args(&args) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("forge-executor: {error}");
            return std::process::ExitCode::from(2);
        }
    };
    // Fixed child environment, applied before any thread exists (the async
    // runtime is built below). Edition 2021: `set_var` is a safe call.
    for (key, value) in child_environment(&parsed) {
        std::env::set_var(key, value);
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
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
        Err(error @ ForgeExecutorError::Experiment(_)) => {
            eprintln!("forge-executor: {error}");
            std::process::ExitCode::from(1)
        }
        Err(error) => {
            eprintln!("forge-executor: {error}");
            std::process::ExitCode::from(2)
        }
    }
}
