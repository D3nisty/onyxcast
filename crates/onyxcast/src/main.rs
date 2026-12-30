//! Onyxcast, a themeable streaming and recording client.
//!
//! Without arguments it opens the main window (phase 2). `onyxcast record`
//! is the headless proof of concept from phase 1. The window runs once per
//! settings folder and logs to its `logs` as well as stderr.

#[cfg(windows)]
mod record;

mod logs;

use std::process::ExitCode;

#[cfg(windows)]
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

/// The headless recorder has never been more than a test on Windows.
#[cfg(not(windows))]
const USAGE: &str = "\
Usage:
  onyxcast                    Open the Onyxcast window
  onyxcast version            Print the Onyxcast and libobs versions

Log detail: set RUST_LOG, e.g. RUST_LOG=libobs=info.
";

/// Sets up logging to stderr and, with `file`, to that log file too.
fn init_logging(file: Option<logs::Tee>) {
    let mut builder = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,libobs=warn"),
    );
    builder
        .format_timestamp_millis()
        // Whatever RUST_LOG says: the HTTP and WebSocket libraries log
        // request URLs and headers at debug level, which carry tokens
        // (Streamlabs wants its token in the URL). Onyxcast's own logs
        // never do (docs/concept.md §5.6).
        .filter_module("ureq", log::LevelFilter::Info)
        .filter_module("ureq_proto", log::LevelFilter::Info)
        .filter_module("tungstenite", log::LevelFilter::Info);
    if let Some(tee) = file {
        builder.target(env_logger::Target::Pipe(Box::new(tee)));
    }
    builder.init();
}

/// The local time as log file names have it: `YYYY-MM-DD_HH-MM-SS`.
#[cfg(any(windows, target_os = "macos"))]
fn stamp() -> String {
    match onyxcast_obs::local_time(std::time::SystemTime::now()) {
        Some(t) => format!(
            "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
            t.year, t.month, t.day, t.hour, t.minute, t.second
        ),
        None => "unknown-time".into(),
    }
}

/// Set for the copy that takes over from one that restarts (a restored
/// backup, docs/concept.md §5.63).
#[cfg(any(windows, target_os = "macos"))]
const RESTARTED: &str = "ONYXCAST_RESTARTED";

/// The lock that makes this the only copy; `None` if another one runs. One
/// that restarts holds it until it has ended, and its files with it.
#[cfg(any(windows, target_os = "macos"))]
fn claim(name: &str) -> std::io::Result<Option<onyxcast_obs::InstanceLock>> {
    let mut tries = if std::env::var_os(RESTARTED).is_some() {
        100
    } else {
        0
    };
    loop {
        match onyxcast_obs::claim_instance(name) {
            Ok(None) if tries > 0 => tries -= 1,
            claimed => return claimed,
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Starts the next copy, which waits until this one has ended.
#[cfg(any(windows, target_os = "macos"))]
fn start_again() {
    let started = std::env::current_exe()
        .and_then(|exe| std::process::Command::new(exe).env(RESTARTED, "1").spawn());
    match started {
        Ok(_) => log::info!("starting again"),
        Err(err) => log::error!("cannot start again: {err}"),
    }
}

/// Opens the window, once per settings folder: a second start brings the
/// running one forward and ends (docs/concept.md §3).
#[cfg(any(windows, target_os = "macos"))]
fn run_window() -> ExitCode {
    let dir = onyxcast_core::app_dir();
    let key = dir
        .as_ref()
        .map_or_else(String::new, |d| d.display().to_string());
    let name = onyxcast_obs::instance_name(&key);
    let lock = match claim(&name) {
        Ok(Some(lock)) => Some(lock),
        Ok(None) => {
            // Restoring it is the user's own action: they started us.
            // One that doesn't listen is an older version.
            if !onyxcast_obs::ask_running_instance(&name)
                && !onyxcast_obs::bring_instance_forward(&["Onyxcast", "Onyxcast Mini"])
            {
                eprintln!("Onyxcast is already running.");
            }
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            // Better two copies than none.
            eprintln!("warning: cannot check for a running Onyxcast: {err}");
            None
        }
    };
    // The installer looks for this name (installer/onyxcast.iss).
    let _running = onyxcast_obs::mark_running(r"Local\Onyxcast")
        .inspect_err(|err| eprintln!("warning: the installer won't see this Onyxcast: {err}"));
    // Only now: rotating would delete the running copy's logs otherwise.
    let file = dir.and_then(|d| match logs::open(&d.join("logs"), &stamp()) {
        Ok((tee, _)) => Some(tee),
        Err(err) => {
            eprintln!("warning: no log file: {err}");
            None
        }
    });
    init_logging(file);
    log::info!("Onyxcast {}", env!("CARGO_PKG_VERSION"));
    // A panic's message goes to the log file too, not only to stderr.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!("panic: {info}");
        default_hook(info);
    }));
    if lock.is_some()
        && let Err(err) = onyxcast_obs::on_second_start(&name, onyxcast_ui::come_forward)
    {
        log::warn!("a second start will not bring this one forward: {err}");
    }
    match onyxcast_ui::run(onyxcast_core::CoreConfig::default()) {
        Ok(()) => {
            if onyxcast_ui::wants_restart() {
                start_again();
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            log::error!("{err}");
            ExitCode::FAILURE
        }
    }
}

// Per-monitor DPI awareness, which DXGI desktop duplication requires, comes
// from the manifest that build.rs embeds.
fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(any(windows, target_os = "macos"))]
    if args.is_empty() {
        return run_window();
    }
    init_logging(None);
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
        Some("help" | "--help" | "-h") => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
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
    #[cfg(any(windows, target_os = "macos"))]
    println!(
        "libobs {} (pinned {})",
        onyxcast_obs::version(),
        onyxcast_obs::PINNED_VERSION
    );
}
