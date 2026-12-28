//! The voices of macOS (`../speech.rs`), through its own `say` program.

use std::io::Write;
use std::process::{Command, Stdio};

use onyxcast_core::SpeechSettings;

use super::{Say, folder};

const PROGRAM: &str = "/usr/bin/say";
/// How many words a minute most voices say when nothing is asked for.
const USUAL: f64 = 175.0;

/// The names of the voices on this Mac, each with its language.
pub(crate) fn voices() -> Vec<(String, String)> {
    let listed = Command::new(PROGRAM).args(["-v", "?"]).output();
    match listed {
        Ok(output) => (String::from_utf8_lossy(&output.stdout).lines())
            .filter_map(voice)
            .collect(),
        Err(err) => {
            log::warn!("no voices to read alerts with: {err}");
            Vec::new()
        }
    }
}

/// `Eddy (German (Germany)) de_DE    # Hallo! Ich heiße Eddy.`
fn voice(line: &str) -> Option<(String, String)> {
    let (voice, _) = line.split_once('#')?;
    let (name, language) = voice.trim().rsplit_once(char::is_whitespace)?;
    let name = name.trim();
    (!name.is_empty()).then(|| (name.to_owned(), language.replace('_', "-")))
}

/// A WAV file of it.
pub(super) fn speak(say: &Say) -> Result<Vec<u8>, String> {
    let folder = folder().ok_or("no folder for it")?;
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    // `say` can't write to a pipe. Several may be made at once.
    let file = folder.join(format!("{:?}.part.wav", std::thread::current().id()));
    let sound = speak_to(say, &file);
    let _ = std::fs::remove_file(&file);
    sound
}

fn speak_to(say: &Say, file: &std::path::Path) -> Result<Vec<u8>, String> {
    let (slowest, fastest) = SpeechSettings::SPEED;
    let speed = f64::from(say.speed.clamp(slowest, fastest)) / 100.0;
    let mut command = Command::new(PROGRAM);
    // The text comes from viewers: it is read, never an argument.
    command
        .args(["-f", "-", "--data-format=LEI16@22050", "-r"])
        .arg(format!("{:.0}", USUAL * speed))
        .arg("-o")
        .arg(file)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // A voice that is gone: the one macOS uses.
    if !say.voice.is_empty() && voices().iter().any(|(name, _)| *name == say.voice) {
        command.arg("-v").arg(&say.voice);
    }
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    if let Some(mut input) = child.stdin.take() {
        input
            .write_all(say.text.as_bytes())
            .map_err(|e| e.to_string())?;
    }
    let done = child.wait().map_err(|e| e.to_string())?;
    if !done.success() {
        return Err(format!("say: {done}"));
    }
    std::fs::read(file).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::voice;

    #[test]
    fn lines_of_the_list() {
        let is = |line, name: &str, language: &str| {
            assert_eq!(voice(line), Some((name.into(), language.into())));
        };
        is("Anna    de_DE    # Hallo!", "Anna", "de-DE");
        is(
            "Eddy (German (Germany)) de_DE    # Hallo! #1",
            "Eddy (German (Germany))",
            "de-DE",
        );
        assert_eq!(voice(""), None);
        assert_eq!(voice("de_DE # x"), None);
    }
}
