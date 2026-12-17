//! Onyxcast, a themeable streaming and recording client.
//!
//! Without arguments it opens the main window (phase 2). `onyxcast record`
//! is the headless proof of concept from phase 1.

#[cfg(windows)]
mod record;

use std::process::ExitCode;

const USAGE: &str = "\
Usage:
  onyxcast                    Open the Onyxcast window
  onyxcast record [options]   Record the screen to an MKV file (headless PoC)
  onyxcast version            Print the Onyxcast and libobs versions

Options for `record`:
  --seconds <N>          Length of the recording (default 10)
  --output <FILE>        Output file (default: Videos\\onyxcast-<time>.mkv)
  --encoder <E>          auto | nvenc | x264 (default auto: NVENC if available)
  --source <S>           monitor | game (default monitor; game = any fullscreen game)
  --no-audio             Don't record desktop audio

Log detail: set RUST_LOG, e.g. RUST_LOG=libobs=info.
";

// Per-monitor DPI awareness, which DXGI desktop duplication requires, comes
// from the manifest that build.rs embeds.
fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,libobs=warn"))
        .format_timestamp_millis()
        // Whatever RUST_LOG says: the HTTP and WebSocket libraries log
        // request URLs and headers at debug level, which carry tokens
        // (Streamlabs wants its token in the URL). Onyxcast's own logs
        // never do (docs/concept.md §5.6).
        .filter_module("ureq", log::LevelFilter::Info)
        .filter_module("ureq_proto", log::LevelFilter::Info)
        .filter_module("tungstenite", log::LevelFilter::Info)
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        #[cfg(windows)]
        None => match onyxcast_ui::run(onyxcast_core::CoreConfig::default()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("version" | "--version" | "-V") => {
            print_version();
            ExitCode::SUCCESS
        }
        #[cfg(windows)]
        Some("record") => match record::Options::parse(&args[1..]).and_then(|o| record::run(&o)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::FAILURE
            }
        },
        Some("help" | "--help" | "-h") => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        #[cfg(not(windows))]
        None => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("error: unknown command `{other}`\n\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

fn print_version() {
    println!("Onyxcast {}", env!("CARGO_PKG_VERSION"));
    #[cfg(windows)]
    println!(
        "libobs {} (pinned {})",
        onyxcast_obs::version(),
        onyxcast_obs::PINNED_VERSION
    );
}
