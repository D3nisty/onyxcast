//! `Onyxcast.exe`, the program testers start at the top of a release
//! folder (`docs/concept.md` §8.4). The real `onyxcast.exe` has to live in
//! `bin\64bit` next to libobs, whose helper programs are started from the
//! executable's folder; this only starts it there, without a console
//! window, passing its arguments on, and exits.

#![windows_subsystem = "windows"]

use std::path::PathBuf;
use std::process::{Command, ExitCode};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// `CREATE_NO_WINDOW`: `onyxcast.exe` is a console program (its log also
/// goes to stderr); started from here it gets no console window.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn main() -> ExitCode {
    let Some(app) = app_path() else {
        return ExitCode::FAILURE;
    };
    let mut command = Command::new(&app);
    command.args(std::env::args_os().skip(1));
    if let Some(dir) = app.parent() {
        command.current_dir(dir);
    }
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    match command.spawn() {
        Ok(_) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

/// `bin\64bit\onyxcast.exe` beside this program.
fn app_path() -> Option<PathBuf> {
    let me = std::env::current_exe().ok()?;
    Some(me.parent()?.join("bin").join("64bit").join("onyxcast.exe"))
}
