//! Controls Sony cameras for Onyxcast. It reads requests from stdin and
//! writes replies and events to stdout, one JSON object a line, and ends when
//! stdin closes. README.md has the protocol.

mod backend;
mod codec;
#[cfg(feature = "sdk")]
mod sdk;
mod server;
mod sim;

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use backend::{Backend, News, Outlet};
use server::Server;

/// What the main thread waits for.
pub enum Message {
    Line(String),
    /// Stdin closed: Onyxcast is gone or has let go.
    End,
    News(News),
}

/// How long cameras get to say goodbye once stdin closed.
const GOODBYE: Duration = Duration::from_secs(3);

const USAGE: &str = "\
Usage: onyxcast-sony-camera [--simulate[=FILE]] | --version

Onyxcast starts this program itself. It speaks JSON lines on stdin and stdout.

  --simulate   simulated cameras instead of real ones; no library needed.
               What is written to FILE makes trouble (see src/sim.rs)
  --version    print the version, and the library's";

fn main() {
    quiet_errors();
    let mut simulate = false;
    let mut control = std::env::var_os("ONYXCAST_CAMERA_SIM_CONTROL").map(PathBuf::from);
    for argument in std::env::args().skip(1) {
        match argument.as_str() {
            "--simulate" => simulate = true,
            "--version" => {
                let library = library_version();
                let library = library.as_deref().unwrap_or("none");
                println!("{} (library: {library})", env!("CARGO_PKG_VERSION"));
                return;
            }
            other => {
                let Some(file) = other.strip_prefix("--simulate=") else {
                    eprintln!("{USAGE}");
                    std::process::exit(2);
                };
                simulate = true;
                control = Some(file.into());
            }
        }
    }

    let (sender, messages) = mpsc::channel();
    let news = Outlet(sender.clone());
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if !line.trim().is_empty() && sender.send(Message::Line(line)).is_err() {
                return;
            }
        }
        let _ = sender.send(Message::End);
        // The library may hang; the program must not outlive Onyxcast.
        std::thread::sleep(GOODBYE);
        std::process::exit(1);
    });

    if simulate {
        return serve(sim::Sim::new(news, control), &messages);
    }
    #[cfg(feature = "sdk")]
    if let Some(sdk) = sdk::Sdk::open(news) {
        return serve(sdk, &messages);
    }
    serve(backend::Nothing, &messages);
}

#[cfg(feature = "sdk")]
fn library_version() -> Option<String> {
    sdk::version()
}

#[cfg(not(feature = "sdk"))]
fn library_version() -> Option<String> {
    None
}

fn serve(backend: impl Backend, messages: &Receiver<Message>) {
    let mut server = Server::new(backend);
    let mut stdout = std::io::stdout().lock();
    loop {
        for line in server.output() {
            if writeln!(stdout, "{line}").is_err() {
                return server.close();
            }
        }
        let _ = stdout.flush();
        let now = Instant::now();
        let message = match server.next(now) {
            Some(at) => messages.recv_timeout(at.saturating_duration_since(now)),
            None => messages.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let now = Instant::now();
        let goes_on = match message {
            Ok(Message::Line(line)) => server.line(&line, now),
            Ok(Message::News(news)) => {
                server.news(news, now);
                true
            }
            Err(RecvTimeoutError::Timeout) => true,
            Ok(Message::End) | Err(RecvTimeoutError::Disconnected) => false,
        };
        if !goes_on {
            server.close();
            for line in server.output() {
                let _ = writeln!(stdout, "{line}");
            }
            return;
        }
        server.tick(now);
    }
}

/// A crash or a missing library must not put a window over a live stream.
#[cfg(windows)]
fn quiet_errors() {
    const FAIL_CRITICAL_ERRORS: u32 = 1;
    const NO_FAULT_BOX: u32 = 2;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetErrorMode(mode: u32) -> u32;
    }
    // SAFETY: takes flags by value and can't fail.
    unsafe {
        SetErrorMode(FAIL_CRITICAL_ERRORS | NO_FAULT_BOX);
    }
}

#[cfg(not(windows))]
fn quiet_errors() {}
