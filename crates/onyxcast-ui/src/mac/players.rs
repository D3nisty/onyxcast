//! What plays on a Mac (`../now_playing.rs`). macOS keeps what its own
//! media keys overlay knows to itself, so the players are asked: Spotify
//! and Music can tell with AppleScript. The first time macOS asks the user
//! whether Onyxcast may. Browsers can't tell.

use std::io::{BufRead, BufReader};
use std::process::{Child, ChildStdout, Command, Stdio};

use onyxcast_services::{ImageStore, RemoteImage};
use serde::Deserialize;

use super::*;

const SCRIPT: &str = include_str!("players.js");
/// The players that can be asked; also the names of their programs.
const PLAYERS: [&str; 2] = ["Spotify", "Music"];
/// How often to see whether one has started.
const LOOK: Duration = Duration::from_secs(2);

#[derive(Deserialize)]
struct Answer {
    tracks: Vec<Told>,
    refused: bool,
}

/// A song as `players.js` writes it. Times are seconds.
#[derive(Deserialize)]
struct Told {
    app: String,
    title: String,
    artist: String,
    album: String,
    playing: bool,
    position: f64,
    duration: f64,
    /// The address of the cover, if the player gives one.
    cover: String,
}

/// The covers: Spotify gives an address, Music the picture itself.
#[derive(Default)]
struct Covers {
    store: Option<Arc<ImageStore>>,
    loading: Option<Arc<RemoteImage>>,
    /// Music's, with the song it is of.
    music: (String, Option<Arc<Frames>>),
}

impl Covers {
    fn of(&mut self, song: &Told) -> Option<Arc<Frames>> {
        if song.app == "Music" {
            let key = format!("{}\n{}\n{}", song.title, song.artist, song.album);
            if self.music.0 != key {
                self.music = (key, cover_from_music());
            }
            return self.music.1.clone();
        }
        // Spotify's own server, or nothing is loaded.
        if !song.cover.starts_with("https://i.scdn.co/") {
            return None;
        }
        if self.loading.as_ref().is_none_or(|c| c.url() != song.cover) {
            let store = self.store.get_or_insert_with(ImageStore::new);
            self.loading = Some(store.get(&song.cover));
        }
        self.loading.as_ref()?.frames()
    }
}

fn cover_from_music() -> Option<Arc<Frames>> {
    // The picture comes as text: «data tdta89504E47…».
    let script =
        "tell application id \"com.apple.Music\" to get raw data of artwork 1 of current track";
    let output = Command::new("/usr/bin/osascript")
        .args(["-e", script])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let bytes = picture_in(std::str::from_utf8(&output.stdout).ok()?)?;
    decode_image(&bytes).ok().map(Arc::new)
}

/// The bytes AppleScript writes as `«data tdta…»`.
fn picture_in(text: &str) -> Option<Vec<u8>> {
    let hex = text.trim().strip_prefix("«data ")?.strip_suffix('»')?;
    let digits = hex.as_bytes().get(4..)?;
    let (pairs, []) = digits.as_chunks::<2>() else {
        return None;
    };
    (pairs.iter())
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

pub(super) fn run(watch: &Watch) {
    let mut covers = Covers::default();
    let mut warned = false;
    loop {
        let players = running();
        if !players.is_empty()
            && let Err(err) = ask(&players, watch, &mut covers, &mut warned)
        {
            log::debug!("now playing: {err}");
        }
        watch.set(Vec::new());
        std::thread::sleep(LOOK);
    }
}

fn running() -> Vec<&'static str> {
    (PLAYERS.into_iter())
        .filter(|name| onyxcast_core::is_process_running(name))
        .collect()
}

/// Ends its program with itself.
struct Script(Child);

impl Script {
    fn start(players: &[&str]) -> std::io::Result<(Self, ChildStdout)> {
        let mut child = Command::new("/usr/bin/osascript")
            .args(["-l", "JavaScript", "-e", SCRIPT])
            .args(players)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let lines = child.stdout.take().expect("stdout is a pipe");
        Ok((Self(child), lines))
    }
}

impl Drop for Script {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Passes on what these players say until one ends or another starts.
fn ask(
    players: &[&str],
    watch: &Watch,
    covers: &mut Covers,
    warned: &mut bool,
) -> std::io::Result<()> {
    let (_script, lines) = Script::start(players)?;
    for line in BufReader::new(lines).lines() {
        let answer: Answer = serde_json::from_str(&line?)?;
        if answer.refused && !*warned {
            log::warn!("now playing: macOS doesn't let Onyxcast ask the player");
            *warned = true;
        }
        let mut tracks: Vec<Track> = (answer.tracks.into_iter())
            .filter(|song| !song.title.trim().is_empty())
            .map(|song| track(song, covers))
            .collect();
        tracks.sort_by_key(|track| !track.playing);
        for track in &tracks {
            remember_player(&track.app);
        }
        watch.set(tracks);
        if running() != players {
            break;
        }
    }
    Ok(())
}

fn track(song: Told, covers: &mut Covers) -> Track {
    let seconds = |s: f64| Duration::try_from_secs_f64(s).unwrap_or_default();
    Track {
        cover: covers.of(&song),
        playing: song.playing,
        position: seconds(song.position),
        duration: seconds(song.duration),
        at: Instant::now(),
        title: song.title,
        artist: song.artist,
        album: song.album,
        app: song.app,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_script_says() {
        let line = r#"{"tracks":[{"app":"Spotify","title":"A","artist":"B","album":"",
            "playing":true,"position":12.5,"duration":200,"cover":"http://example.com/a"}],
            "refused":false}"#;
        let answer: Answer = serde_json::from_str(line).unwrap();
        let song = answer.tracks.into_iter().next().unwrap();
        let track = track(song, &mut Covers::default());
        assert_eq!(track.position, Duration::from_millis(12_500));
        assert_eq!(track.duration, Duration::from_secs(200));
        assert!(track.cover.is_none() && track.playing);
    }

    #[test]
    fn a_picture_as_text() {
        assert_eq!(
            picture_in("«data tdtaFF0a10»\n"),
            Some(vec![0xFF, 0x0A, 0x10])
        );
        assert_eq!(picture_in("«data tdtaFF0»"), None);
        assert_eq!(picture_in("missing value"), None);
    }

    /// Without a player to ask: that would start or question one.
    #[test]
    fn the_script_runs() {
        let (_script, lines) = Script::start(&[]).unwrap();
        let line = BufReader::new(lines).lines().next().unwrap().unwrap();
        let answer: Answer = serde_json::from_str(&line).unwrap();
        assert!(answer.tracks.is_empty() && !answer.refused);
    }
}
