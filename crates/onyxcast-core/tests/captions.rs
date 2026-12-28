//! Live captions from sound files, through commands and events: how good
//! and how quick they are, the closed captions two RTMP servers of this
//! test on 127.0.0.1 get, and the subtitles of a recording that is paused
//! and split. The files play without anybody hearing them; no audio device
//! is opened. Needs a Direct3D 11 GPU and the downloaded models, so it is
//! ignored by default:
//!
//!     cargo test -p onyxcast-core --test captions -- --ignored --nocapture
//!
//! `ONYXCAST_SPEECH_DIR` is the folder the app downloads to
//! (`%APPDATA%\Onyxcast\speech`, on a Mac
//! `~/Library/Application Support/Onyxcast/speech`), `ONYXCAST_SPEECH_WAV` one with `de.wav`
//! and `en.wav`, about 40 s of speech each, and what is said in `de.txt`
//! and `en.txt`.
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

mod helpers;

mod rtmp;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioChannel, AudioInfo, AudioSettings, Caption, CaptionConfig, CaptionFeed,
    CaptionLanguage, CaptionSettings, CaptionState, Command, Core, CoreConfig, Destination,
    DestinationInfo, DestinationState, Event, ItemId, Profile, RecordingState, SourceInfo,
    SourceKind, SpeechFiles, SpeechFinder, StreamState, VideoEncoder, caption_channel,
    delete_other_destination_keys, delete_stream_key, store_destination_key, store_stream_key,
};
use onyxcast_obs::{clock_ns, outstanding_allocations};
use rtmp::RtmpServer;

const TIMEOUT: Duration = Duration::from_secs(60);
/// A profile name only this test uses, so its stream keys can't clash.
const PROFILE: &str = "onyxcast-captions-test";

/// Everything that is logged: speech must not be in it.
struct Log(Mutex<String>);

static LOG: Log = Log(Mutex::new(String::new()));

impl log::Log for Log {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        let line = format!("{} {}\n", record.level(), record.args());
        if record.level() <= log::Level::Warn || line.contains("captions:") {
            print!("{line}");
        }
        self.0.lock().unwrap().push_str(&line);
    }
    fn flush(&self) {}
}

struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    captions: CaptionState,
    mixer: Vec<AudioInfo>,
    sources: Vec<SourceInfo>,
    stream: StreamState,
    destinations: Vec<DestinationInfo>,
    recording: RecordingState,
    notices: Vec<String>,
}

impl App {
    fn take(&mut self, event: Event) {
        match event {
            Event::Failed(err) => panic!("core failed: {err}"),
            Event::Captions(state) => {
                println!("captions: {state:?}");
                self.captions = state;
            }
            Event::Mixer(list) => self.mixer = list,
            Event::Sources(list) => self.sources = list,
            Event::Stream(state) => self.stream = state,
            Event::Destinations(list) => self.destinations = list,
            Event::Recording(state) => self.recording = state,
            Event::Notice(text) => {
                println!("notice: {text}");
                self.notices.push(text);
            }
            _ => {}
        }
    }

    #[track_caller]
    fn until(&mut self, what: &str, mut done: impl FnMut(&App) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out: {what}\ncaptions {:?}\nstream {:?}\ndestinations {:#?}\n\
                 recording {:?}\nnotices {:#?}",
                self.captions,
                self.stream,
                self.destinations,
                self.recording,
                self.notices
            );
            if let Ok(event) = self.rx.recv_timeout(Duration::from_millis(50)) {
                self.take(event);
            }
        }
    }

    fn wait(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            if let Ok(event) = self.rx.recv_timeout(left) {
                self.take(event);
            }
        }
    }

    /// Plays `file` once as the source `name`; returns when it began.
    fn play(&mut self, name: &str, file: &Path) -> u64 {
        let started = clock_ns();
        self.core.send(Command::CreateSource {
            scene: None,
            kind: SourceKind::Media,
            name: name.into(),
            settings: serde_json::json!({
                "is_local_file": true,
                "local_file": file.to_string_lossy().replace('\\', "/"),
                "looping": false,
            })
            .to_string(),
        });
        self.until("it is in the mixer", |a| {
            a.mixer.iter().any(|m| m.name == name)
        });
        started
    }

    fn remove(&mut self, name: &str) {
        let id: ItemId = self.sources.iter().find(|s| s.name == name).unwrap().id;
        self.core.send(Command::RemoveSource(id));
    }

    fn live(&self) -> bool {
        !self.destinations.is_empty()
            && (self.destinations.iter()).all(|d| matches!(d.state, DestinationState::Live { .. }))
    }
}

fn text(captions: &[Caption]) -> String {
    let words: Vec<&str> = (captions.iter().flat_map(|c| &c.words))
        .map(|w| w.text.as_str())
        .collect();
    words.join(" ")
}

fn plain(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// Wrong, missing and surplus words.
fn errors(heard: &str, said: &str) -> (usize, usize) {
    let (heard, said) = (plain(heard), plain(said));
    let mut row: Vec<usize> = (0..=said.len()).collect();
    for (i, word) in heard.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, reference) in said.iter().enumerate() {
            let next = (row[j + 1] + 1)
                .min(row[j] + 1)
                .min(diagonal + usize::from(word != reference));
            diagonal = std::mem::replace(&mut row[j + 1], next);
        }
    }
    (row[said.len()], said.len())
}

/// How long after they were said the words were there, in ms: the middle
/// and the longest.
fn delays(captions: &[Caption], (clock, instant): (u64, Instant)) -> (u64, u64) {
    let mut delays: Vec<u64> = (captions.iter().flat_map(|c| &c.words))
        .map(|w| {
            let shown = clock + w.shown.duration_since(instant).as_nanos() as u64;
            shown.saturating_sub(w.from) / 1_000_000
        })
        .collect();
    delays.sort_unstable();
    (
        delays.get(delays.len() / 2).copied().unwrap_or_default(),
        delays.last().copied().unwrap_or_default(),
    )
}

/// The subtitles in an `.srt` file: from, to (ms) and text.
fn subtitles(path: &Path) -> Vec<(u64, u64, String)> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    let ms = |t: &str| -> u64 {
        let n: Vec<u64> = t
            .split([':', ','])
            .map(|n| n.trim().parse().unwrap())
            .collect();
        ((n[0] * 60 + n[1]) * 60 + n[2]) * 1000 + n[3]
    };
    (text.split("\n\n").filter(|b| !b.is_empty()).enumerate())
        .map(|(i, block)| {
            let mut lines = block.lines();
            assert_eq!(lines.next(), Some((i + 1).to_string().as_str()));
            let (from, to) = lines.next().unwrap().split_once(" --> ").unwrap();
            (ms(from), ms(to), lines.collect::<Vec<_>>().join(" "))
        })
        .collect()
}

fn memory() -> String {
    let id = std::process::id();
    if cfg!(target_os = "macos") {
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &id.to_string()])
            .output()
            .unwrap();
        return format!("{} K", String::from_utf8_lossy(&out.stdout).trim());
    }
    let filter = format!("PID eq {id}");
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &filter, "/FO", "CSV", "/NH"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .rsplit("\",\"")
        .next()
        .unwrap_or("?")
        .to_owned()
}

#[test]
#[ignore = "needs a Direct3D 11 GPU, the speech models and sound files"]
fn captions_from_sound_files() {
    let (Some(models), Some(sounds)) = (
        std::env::var_os("ONYXCAST_SPEECH_DIR").map(PathBuf::from),
        std::env::var_os("ONYXCAST_SPEECH_WAV").map(PathBuf::from),
    ) else {
        panic!("set ONYXCAST_SPEECH_DIR and ONYXCAST_SPEECH_WAV");
    };
    log::set_logger(&LOG).unwrap();
    log::set_max_level(log::LevelFilter::Trace);
    let folder = std::env::temp_dir().join(format!("onyxcast-captions-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let recordings = folder.join("recordings");
    helpers::stage();

    let main = RtmpServer::start();
    let second = RtmpServer::start();
    let mut profile = Profile::default();
    profile.encoder.video = VideoEncoder::X264;
    profile.encoder.video_bitrate_kbps = 800;
    profile.encoder.keyframe_secs = 1;
    profile.video.output_width = 640;
    profile.video.output_height = 360;
    profile.video.fps = 30;
    profile.stream.server = main.url();
    profile.destinations = vec![Destination {
        name: "Second".into(),
        enabled: true,
        server: second.url(),
        ..Destination::new()
    }];
    store_stream_key(PROFILE, "main-key").unwrap();
    store_destination_key(PROFILE, &profile.destinations[0].id, "second-key").unwrap();

    let mut audio = AudioSettings::default();
    for channel in AudioChannel::ALL {
        audio.set_device(channel, AUDIO_DISABLED);
    }
    let feed = Arc::new(CaptionFeed::default());
    let find = SpeechFinder(Arc::new(move |language: CaptionLanguage| {
        let dir = models.join(format!("{}-kroko-2025-08-06", language.key()));
        Ok(SpeechFiles {
            library_dir: models.join("engine-2.0.4"),
            encoder: dir.join("encoder.onnx"),
            decoder: dir.join("decoder.onnx"),
            joiner: dir.join("joiner.onnx"),
            tokens: dir.join("tokens.txt"),
        })
    }));
    let (tx, rx) = mpsc::channel();
    let core = Core::spawn(
        CoreConfig {
            plugin_config_dir: Some(folder.join("plugin-config")),
            recordings_dir: recordings.clone(),
            profile_name: PROFILE.into(),
            profile: profile.clone(),
            audio,
            scenes_dir: None,
            mixer_filters: None,
            captions: CaptionConfig {
                settings: CaptionSettings::default(),
                feed: feed.clone(),
                find: Some(find),
            },
            ..CoreConfig::default()
        },
        move |event| {
            let _ = tx.send(event);
        },
    )
    .unwrap();
    let mut app = App {
        core,
        rx,
        captions: CaptionState::Off,
        mixer: Vec::new(),
        sources: Vec::new(),
        stream: StreamState::Idle,
        destinations: Vec::new(),
        recording: RecordingState::Idle,
        notices: Vec::new(),
    };
    app.wait(Duration::from_secs(1));
    assert_eq!(app.captions, CaptionState::Off);
    let without = memory();

    // --- The channel to listen to isn't there yet ---------------------------
    let mut settings = CaptionSettings {
        enabled: true,
        language: "de".into(),
        channel: caption_channel(None, "Speech"),
        in_stream: true,
        file: true,
        hidden_words: vec!["Boss".into()],
    };
    app.core.send(Command::SetCaptions(settings.clone()));
    app.until("the model is loading", |a| {
        a.captions == CaptionState::Loading
    });
    app.until("it is loaded", |a| a.captions == CaptionState::NoChannel);
    println!("memory: {without} without, {} with the model", memory());

    // --- German, streamed to two and recorded -----------------------------------
    app.core.send(Command::StartStreaming);
    app.until("both are live", App::live);
    app.core.send(Command::StartRecording);
    app.until("recording", |a| {
        matches!(a.recording, RecordingState::Recording { .. })
    });
    let clocks = (clock_ns(), Instant::now());
    let started = app.play("Speech", &sounds.join("de.wav"));
    app.until("it listens", |a| a.captions == CaptionState::Listening);
    app.wait(Duration::from_secs(12));
    app.core.send(Command::SplitRecording);
    app.wait(Duration::from_secs(8));
    app.core.send(Command::SetRecordingPaused(true));
    app.until("paused", |a| {
        matches!(a.recording, RecordingState::Paused { .. })
    });
    let paused = clock_ns();
    app.wait(Duration::from_secs(5));
    app.core.send(Command::SetRecordingPaused(false));
    app.until("going on", |a| {
        matches!(a.recording, RecordingState::Recording { .. })
    });
    let resumed = clock_ns();
    // The file is 44 s long.
    app.wait(Duration::from_secs(46).saturating_sub(Duration::from_nanos(clock_ns() - started)));
    app.core.send(Command::StopRecording);
    app.until("the recording is done", |a| {
        a.recording == RecordingState::Idle
    });
    let german = feed.snapshot().1;
    let said = std::fs::read_to_string(sounds.join("de.txt")).unwrap();
    let heard = text(&german);
    let (wrong, all) = errors(&heard.replace("***", "Boss"), &said);
    println!(
        "{heard}\nGerman: {wrong} of {all} words wrong, delay {:?} ms",
        delays(&german, clocks)
    );
    assert!(wrong * 10 < all, "too many errors");
    assert!(heard.contains("***") && !heard.contains("Boss"));

    // --- The subtitles -----------------------------------------------------------
    // Written once the last words had the time to come.
    app.wait(Duration::from_secs(5));
    let mut files: Vec<PathBuf> = std::fs::read_dir(&recordings)
        .unwrap()
        .map(|f| f.unwrap().path())
        .collect();
    files.sort();
    println!("{files:#?}");
    assert_eq!(files.len(), 4, "two parts with their subtitles");
    let videos: Vec<&PathBuf> = files
        .iter()
        .filter(|f| f.extension().unwrap() != "srt")
        .collect();
    let parts: Vec<_> = videos
        .iter()
        .map(|v| subtitles(&v.with_extension("srt")))
        .collect();
    for (video, part) in videos.iter().zip(&parts) {
        println!("{}: {part:#?}", video.display());
        assert!(!part.is_empty());
        assert!(part.windows(2).all(|w| w[0].1 <= w[1].0), "overlapping");
        assert!(
            part.iter()
                .all(|(from, to, _)| from < to && to - from < 8000)
        );
    }
    let written: String = parts
        .iter()
        .flatten()
        .map(|p| p.2.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(!written.contains("Boss"));
    // What was said in the pause isn't in it, everything else is.
    let expected: Vec<Caption> = (german.iter().cloned())
        .map(|mut c| {
            c.words.retain(|w| w.from < paused || w.from >= resumed);
            c
        })
        .collect();
    let (wrong, all) = errors(&written, &text(&expected));
    println!("subtitles: {wrong} of {all} words differ");
    assert!(wrong <= 2);

    // --- What the viewers got ----------------------------------------------------
    for server in [&main, &second] {
        let captions = server.publishers()[0].captions.clone();
        println!("{} closed captions", captions.len());
        assert!(captions.len() > 20);
        let all: Vec<&str> = captions.iter().map(|c| c.1.as_str()).collect();
        assert!(all.iter().all(|c| c.lines().count() <= 2));
        assert!(
            all.iter()
                .all(|c| c.lines().all(|l| l.chars().count() <= 32)),
            "{all:#?}"
        );
        let joined = all.join("|");
        assert!(
            joined.contains("gehört") && joined.contains("glaube"),
            "{joined}"
        );
        assert!(!joined.contains("Boss"));
        assert_eq!(all.last(), Some(&""), "cleared after the last words");
        let first = &german[0].words[0];
        println!(
            "first after {:?}",
            captions[0].0.duration_since(first.shown)
        );
        assert!(captions[0].0.duration_since(first.shown) < Duration::from_millis(1500));
    }
    app.core.send(Command::StopStreaming);
    app.until("the stream is over", |a| a.stream == StreamState::Idle);
    app.remove("Speech");
    app.until("nothing to listen to", |a| {
        a.captions == CaptionState::NoChannel
    });

    // --- The subtitles fit the sound: the recordings are listened to again ---------
    for (n, (video, part)) in videos.iter().zip(&parts).enumerate() {
        let name = format!("Part {n}");
        settings.channel = caption_channel(None, &name);
        app.core.send(Command::SetCaptions(settings.clone()));
        let before = feed.snapshot().1.last().map_or(0, |c| c.id);
        let started = app.play(&name, video);
        // Long enough for the second subtitle that begins in the part: the
        // first may begin with a word the pause has cut in two.
        app.wait(Duration::from_secs(14));
        let again: Vec<Caption> = (feed.snapshot().1.into_iter())
            .filter(|c| c.id > before)
            .collect();
        let words: Vec<_> = again.iter().flat_map(|c| &c.words).collect();
        let mut compared = 0;
        for (from, _, text) in part {
            let first: Vec<&str> = text.split(' ').take(2).collect();
            if let Some(at) = words
                .windows(2)
                .find(|w| [&*w[0].text, &*w[1].text] == first[..])
            {
                let heard = at[0].from.saturating_sub(started) / 1_000_000;
                println!("part {n}: {first:?} written at {from} ms, heard at {heard} ms");
                assert!(from.abs_diff(heard) < 700);
                compared += 1;
            }
        }
        assert!(
            compared > 0,
            "nothing to compare in part {n}: {}",
            text(&again)
        );
        app.remove(&name);
        // Sound that follows at once goes on with the same caption.
        app.wait(Duration::from_secs(1));
    }

    // --- English, on a stream that is 4 s late -----------------------------------------
    profile.stream.delay_secs = 4;
    app.core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile.clone()),
    });
    settings.language = "en".into();
    settings.channel = caption_channel(None, "English");
    settings.hidden_words.clear();
    app.core.send(Command::SetCaptions(settings.clone()));
    assert!(app.captions != CaptionState::Loading);
    app.until("the other model is loading", |a| {
        a.captions == CaptionState::Loading
    });
    app.until("it is loaded", |a| a.captions == CaptionState::NoChannel);
    println!("memory with the English model: {}", memory());
    app.core.send(Command::StartStreaming);
    app.until("both are live again", App::live);
    let clocks = (clock_ns(), Instant::now());
    app.play("English", &sounds.join("en.wav"));
    app.wait(Duration::from_secs(39));
    let english = feed.snapshot().1;
    let said = std::fs::read_to_string(sounds.join("en.txt")).unwrap();
    let heard = text(&english);
    let (wrong, all) = errors(&heard, &said);
    println!(
        "{heard}\nEnglish: {wrong} of {all} words wrong, delay {:?} ms",
        delays(&english, clocks)
    );
    assert!(wrong * 10 < all, "too many errors");
    let late = main.publishers()[1].captions.clone();
    let after = late[0].0.duration_since(english[0].words[0].shown);
    println!("first closed caption after {after:?} on the delayed stream");
    assert!(after > Duration::from_millis(3500) && after < Duration::from_millis(6500));

    // --- Muted, and off ------------------------------------------------------------------
    let id = app.mixer.iter().find(|m| m.name == "English").unwrap().id;
    app.core.send(Command::SetAudioMuted(id, true));
    app.until("muted", |a| a.captions == CaptionState::Muted);
    settings.enabled = false;
    app.core.send(Command::SetCaptions(settings));
    app.until("off", |a| a.captions == CaptionState::Off);
    assert!(feed.snapshot().1.is_empty());
    app.wait(Duration::from_secs(2));
    println!("memory after switching off: {}", memory());
    app.core.send(Command::StopStreaming);
    app.until("the stream is over", |a| a.stream == StreamState::Idle);

    drop(app);
    let log = LOG.0.lock().unwrap();
    for word in [
        "willkommen",
        "Lebenspunkte",
        "yesterday",
        "health points",
        "Boss",
    ] {
        assert!(!log.contains(word), "{word:?} was logged");
    }
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug).
    assert!(
        outstanding_allocations() <= 1,
        "{}",
        outstanding_allocations()
    );
    let _ = delete_stream_key(PROFILE);
    let _ = delete_other_destination_keys(PROFILE, &[]);
    let _ = std::fs::remove_dir_all(&folder);
}
