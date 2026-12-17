//! Onyxcast, a themeable streaming and recording client.
//!
//! Phase 0: starts libobs, reports the versions and shuts down again.

use std::process::ExitCode;

fn main() -> ExitCode {
    println!("Onyxcast {}", env!("CARGO_PKG_VERSION"));

    #[cfg(windows)]
    {
        println!(
            "libobs {} (pinned {})",
            onyxcast_obs::version(),
            onyxcast_obs::PINNED_VERSION
        );
        match onyxcast_obs::Context::startup("en-US") {
            Ok(ctx) => {
                println!("libobs started: {}", ctx.is_initialized());
                drop(ctx);
                println!(
                    "libobs shut down, {} allocations outstanding",
                    onyxcast_obs::outstanding_allocations()
                );
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        }
    }

    #[cfg(not(windows))]
    {
        eprintln!("Onyxcast currently runs on Windows only.");
        ExitCode::FAILURE
    }
}
