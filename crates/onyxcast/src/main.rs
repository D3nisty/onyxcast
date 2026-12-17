//! Onyxcast, a themeable streaming and recording client.
//!
//! Phase 1: a headless command-line proof of concept (`onyxcast record`).

#[cfg(windows)]
mod record;

use std::process::ExitCode;

const USAGE: &str = "\
Usage:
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

fn main() -> ExitCode {
    #[cfg(windows)]
    set_dpi_awareness();

    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,libobs=warn"))
        .format_timestamp_millis()
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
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
        Some("help" | "--help" | "-h") | None => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("error: unknown command `{other}`\n\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}

/// Declares the process per-monitor DPI aware (v2), as OBS does in its
/// manifest. Desktop duplication (DXGI monitor capture) refuses to work in
/// processes that are not (`DuplicateOutput1` → `DXGI_ERROR_UNSUPPORTED`).
/// Must run before any window is created.
#[cfg(windows)]
fn set_dpi_awareness() {
    /// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`
    const PER_MONITOR_AWARE_V2: isize = -4;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetProcessDpiAwarenessContext(value: isize) -> i32;
    }

    // SAFETY: plain Win32 call with a documented constant; no pointers.
    if unsafe { SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2) } == 0 {
        log::debug!("SetProcessDpiAwarenessContext failed (already set?)");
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
