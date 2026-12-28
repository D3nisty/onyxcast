//! Twitch Enhanced Broadcasting through commands and events, with a made-up
//! Twitch in this process and RTMP servers of this test on 127.0.0.1: the
//! qualities, their common keyframes and metrics; recording, replay buffer,
//! a further destination, a delay, a dropout and an unreachable server next
//! to them; and every way back to one quality. No audio device is opened
//! and nothing leaves the PC. Needs a Direct3D 11 GPU, so it is ignored by
//! default:
//!
//!     cargo test -p onyxcast-core --test enhanced -- --ignored --nocapture
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

mod helpers;

mod rtmp;

use std::net::TcpListener;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioChannel, AudioSettings, Command, Core, CoreConfig, Destination,
    DestinationInfo, DestinationState, EnhancedService, Event, MAIN_DESTINATION, Profile,
    RecordingState, ReplayState, StreamQuality, StreamState, TWITCH, VideoEncoder,
    delete_other_destination_keys, store_stream_key,
};
use onyxcast_obs::outstanding_allocations;
use rtmp::{Publisher, RtmpServer};
use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(40);
/// A profile name only this test uses, so its stream key can't clash.
const PROFILE: &str = "onyxcast-enhanced-test";
const KEY: &str = "live_42_ownsecret";
const AUTH: &str = "v1_answersecret";

/// Everything logged, to look for secrets.
struct Log(Mutex<String>);

static LOG: Log = Log(Mutex::new(String::new()));

impl log::Log for Log {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        let line = format!("{} {}\n", record.level(), record.args());
        if record.target() != "libobs" || record.level() <= log::Level::Warn {
            print!("{line}");
        }
        self.0.lock().unwrap().push_str(&line);
    }

    fn flush(&self) {}
}

/// The made-up Twitch: what it was asked and what it says.
#[derive(Default)]
struct Twitch {
    asked: Vec<Value>,
    answer: Option<Value>,
    delay: Duration,
}

struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    stream: StreamState,
    recording: RecordingState,
    replay: ReplayState,
    destinations: Vec<DestinationInfo>,
    qualities: Vec<StreamQuality>,
    notices: Vec<String>,
    nvenc: bool,
}

impl App {
    /// Takes in events until `done`, or fails with what was going on.
    #[track_caller]
    fn until(&mut self, what: &str, mut done: impl FnMut(&App) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out: {what}\nstream {:?}\ndestinations {:#?}\nnotices {:#?}",
                self.stream,
                self.destinations,
                self.notices
            );
            let Ok(event) = self.rx.recv_timeout(Duration::from_millis(100)) else {
                continue;
            };
            match event {
                Event::Failed(err) => panic!("core failed: {err}"),
                Event::Ready { nvenc, .. } => self.nvenc = nvenc,
                Event::Stream(state) => self.stream = state,
                Event::Recording(state) => self.recording = state,
                Event::Replay(state) => self.replay = state,
                Event::Destinations(list) => self.destinations = list,
                Event::Qualities(list) => self.qualities = list,
                Event::Notice(text) => {
                    println!("notice: {text}");
                    self.notices.push(text);
                }
                _ => {}
            }
        }
    }

    fn labels(&self) -> Vec<String> {
        self.qualities.iter().map(StreamQuality::label).collect()
    }

    fn noticed(&self, text: &str) -> bool {
        self.notices.iter().any(|n| n.contains(text))
    }

    #[track_caller]
    fn start(&mut self, what: &str) {
        self.notices.clear();
        self.core.send(Command::StartStreaming);
        self.until(what, |a| matches!(a.stream, StreamState::Live { .. }));
    }

    #[track_caller]
    fn stop(&mut self) {
        self.core.send(Command::StopStreaming);
        self.until("the stream is over", |a| a.stream == StreamState::Idle);
        self.until("no qualities are left", |a| a.qualities.is_empty());
    }

    fn apply(&self, profile: &Profile) {
        self.core.send(Command::ApplyProfile {
            name: PROFILE.into(),
            profile: Box::new(profile.clone()),
        });
    }

    /// Waits until `server`'s latest publisher sent `count` more keyframes
    /// in every one of its `tracks`.
    #[track_caller]
    fn keyframes(&mut self, what: &str, server: &RtmpServer, tracks: usize, count: usize) {
        self.until(what, |_| {
            (server.publishers().last()).is_some_and(|p| {
                p.tracks.len() == tracks && p.tracks.iter().all(|t| t.keyframes.len() >= count)
            })
        });
    }
}

fn track(encoder: &str, (width, height): (u32, u32), fps: u32, kbps: u32) -> Value {
    let mut settings = json!({
        "rate_control": "CBR",
        "bitrate": kbps,
        "keyint_sec": 1,
        "profile": "main",
        "bf": 2,
    });
    settings["preset"] = json!(if encoder == "obs_x264" {
        "veryfast"
    } else {
        "p4"
    });
    json!({
        "type": encoder,
        "width": width,
        "height": height,
        "framerate": { "numerator": fps, "denominator": 1 },
        "gpu_scale_type": "OBS_SCALE_BICUBIC",
        "colorspace": "VIDEO_CS_709",
        "range": "VIDEO_RANGE_PARTIAL",
        "format": "VIDEO_FORMAT_NV12",
        "settings": settings,
        "canvas_index": 0,
    })
}

fn answer(server: &str, encoder: &str) -> Value {
    json!({
        "meta": { "service": "IVS", "schema_version": "2025-01-25", "config_id": "test-id" },
        "status": { "result": "success" },
        "ingest_endpoints": [{
            "protocol": "RTMP",
            "url_template": format!("{server}/{{stream_key}}"),
            "authentication": AUTH,
        }],
        "encoder_configurations": [
            track(encoder, (640, 360), 30, 900),
            track(encoder, (426, 240), 30, 400),
            track(encoder, (284, 160), 15, 200),
        ],
        "audio_configurations": {
            "live": [{ "codec": "aac", "track_id": 0, "channels": 2, "settings": { "bitrate": 128 } }],
        },
    })
}

/// Three qualities as answered, with keyframes at the same times and the
/// metrics on each.
#[track_caller]
fn check_qualities(p: &Publisher) {
    assert_eq!(p.key, format!("{AUTH}?clientConfigId=test-id"));
    let sizes: Vec<_> = p.tracks.iter().filter_map(|t| t.size).collect();
    assert_eq!(sizes, [(640, 360), (426, 240), (284, 160)]);
    let count = p.tracks.iter().map(|t| t.keyframes.len()).min().unwrap();
    let first = &p.tracks[0];
    for t in &p.tracks {
        // The last picture of one may still be on its way to the others.
        assert_eq!(t.keyframes[..count], first.keyframes[..count], "{p:#?}");
        assert_eq!(t.metrics, t.keyframes.len(), "{p:#?}");
        assert!(t.frames > t.keyframes.len());
    }
    // Half the frame rate, half the frames.
    let (all, half) = (first.frames as f64, p.tracks[2].frames as f64);
    assert!((all / half - 2.0).abs() < 0.4, "{all} and {half} frames");
    assert!(
        p.headers && p.starts_with_keyframe && p.steady && p.audio > 10,
        "{p:?}"
    );
}

#[track_caller]
fn check_one_quality(p: &Publisher) {
    assert_eq!(p.key, KEY);
    assert_eq!(p.tracks.len(), 1, "{p:?}");
    assert_eq!(p.tracks[0].metrics, 0);
    assert!(p.headers && p.starts_with_keyframe, "{p:?}");
}

#[test]
#[ignore = "needs a GPU"]
fn enhanced_broadcasting() {
    log::set_logger(&LOG).unwrap();
    log::set_max_level(log::LevelFilter::Debug);
    let folder = std::env::temp_dir().join(format!("onyxcast-enhanced-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    helpers::stage();
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug).
    let known_leaks = 1;

    let main = RtmpServer::start();
    let other = RtmpServer::start();
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let nobody = format!("rtmp://{}/live", closed.local_addr().unwrap());
    drop(closed);

    let twitch = Arc::new(Mutex::new(Twitch {
        answer: Some(answer(&main.url(), "obs_x264")),
        ..Twitch::default()
    }));
    let service = EnhancedService::new({
        let twitch = twitch.clone();
        move |question| {
            let (answer, delay) = {
                let mut twitch = twitch.lock().unwrap();
                let question = serde_json::from_str(&question).unwrap();
                twitch.asked.push(question);
                (twitch.answer.clone(), twitch.delay)
            };
            std::thread::sleep(delay);
            match answer {
                Some(answer) => Ok(answer.to_string()),
                None => Err("Twitch can't be reached".into()),
            }
        }
    });
    let say = |answer: Option<Value>| twitch.lock().unwrap().answer = answer;
    let asked = || twitch.lock().unwrap().asked.len();

    let mut profile = Profile::default();
    profile.encoder.video = VideoEncoder::X264;
    profile.encoder.video_bitrate_kbps = 800;
    profile.encoder.keyframe_secs = 1;
    profile.video.output_width = 640;
    profile.video.output_height = 360;
    profile.video.fps = 30;
    profile.recording.folder = Some(folder.clone());
    profile.stream.service = Some(TWITCH.into());
    profile.stream.server = main.url();
    profile.stream.reconnect_retries = 3;
    profile.stream.reconnect_delay_secs = 1;
    profile.stream.enhanced.enabled = true;
    profile.stream.enhanced.max_qualities = 3;
    profile.destinations = vec![Destination {
        name: "Second".into(),
        server: other.url(),
        ..Destination::new()
    }];
    let second = profile.destinations[0].id.clone();
    store_stream_key(PROFILE, KEY).unwrap();

    let mut audio = AudioSettings::default();
    for channel in AudioChannel::ALL {
        audio.set_device(channel, AUDIO_DISABLED);
    }
    let (tx, rx) = mpsc::channel();
    let core = Core::spawn(
        CoreConfig {
            plugin_config_dir: Some(folder.join("plugin-config")),
            recordings_dir: folder.clone(),
            profile_name: PROFILE.into(),
            profile: profile.clone(),
            audio,
            scenes_dir: None,
            mixer_filters: None,
            enhanced: Some(service),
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
        stream: StreamState::Idle,
        recording: RecordingState::Idle,
        replay: ReplayState::Idle,
        destinations: Vec::new(),
        qualities: Vec::new(),
        notices: Vec::new(),
        nvenc: false,
    };

    // --- Without consent nothing is asked; the stream goes out all the same ---
    app.start("live without consent");
    app.keyframes("one quality", &main, 1, 2);
    check_one_quality(main.publishers().last().unwrap());
    assert!(app.noticed("haven't agreed"), "{:?}", app.notices);
    assert_eq!(asked(), 0);
    app.stop();
    app.core.send(Command::AllowPcReport(true));

    // --- Three qualities, next to a recording, the replay buffer and a
    //     further destination ----------------------------------------------------
    app.core.send(Command::StartRecording);
    app.core.send(Command::StartReplayBuffer);
    app.until("recording", |a| {
        matches!(a.recording, RecordingState::Recording { .. }) && a.replay == ReplayState::Active
    });
    app.start("live in three qualities");
    app.keyframes("three qualities", &main, 3, 4);
    assert_eq!(app.labels(), ["360p30", "240p30", "160p15"]);
    assert_eq!(app.qualities[0].kbps, 900);
    check_qualities(main.publishers().last().unwrap());
    app.keyframes("the second destination gets one", &other, 1, 3);
    assert_eq!(other.publishers()[0].tracks[0].metrics, 0);
    assert!(!app.noticed("Enhanced"), "{:?}", app.notices);
    {
        let twitch = twitch.lock().unwrap();
        let question = &twitch.asked[0];
        assert_eq!(question["authentication"], KEY);
        assert_eq!(question["preferences"]["maximum_video_tracks"], 3);
        assert_eq!(question["preferences"]["canvases"][0]["width"], 640);
        let card = &question["capabilities"]["gpu"][0];
        // Those of a Mac are part of the system.
        let known = if cfg!(windows) {
            "driver_version"
        } else {
            "model"
        };
        assert!(card[known].is_string(), "{card}");
    }

    // --- A dropout: all of them come back -------------------------------------
    let before = main.publishers().len();
    main.drop_connections();
    app.until("it connects again", |_| main.publishers().len() > before);
    app.keyframes("three qualities again", &main, 3, 3);
    check_qualities(main.publishers().last().unwrap());
    app.until("live again", |a| {
        matches!(a.destinations[0].state, DestinationState::Live { .. })
    });
    assert!(
        app.destinations
            .iter()
            .all(|d| d.state != DestinationState::Off)
    );

    // --- Stopping and starting the main one asks again --------------------------
    let asked_before = asked();
    app.core
        .send(Command::StopDestination(MAIN_DESTINATION.into()));
    app.until("the main one is off", |a| {
        a.destinations[0].state == DestinationState::Off && a.qualities.is_empty()
    });
    app.keyframes("the second goes on", &other, 1, 8);
    app.core
        .send(Command::StartDestination(MAIN_DESTINATION.into()));
    app.until("the main one is live again", |a| {
        matches!(a.destinations[0].state, DestinationState::Live { .. })
    });
    assert_eq!(asked(), asked_before + 1);
    app.keyframes("three qualities once more", &main, 3, 2);
    app.core.send(Command::StopDestination(second.clone()));
    app.until("the second is off", |a| {
        a.destinations[1].state == DestinationState::Off
    });
    app.keyframes("the main one goes on", &main, 3, 5);
    app.stop();
    app.core.send(Command::SaveReplay);
    app.until("the replay is saved", |a| a.noticed("eplay"));
    app.core.send(Command::StopReplayBuffer);
    app.core.send(Command::StopRecording);
    app.until("the recording is done", |a| {
        a.recording == RecordingState::Idle && a.replay == ReplayState::Idle
    });
    let videos = std::fs::read_dir(&folder).unwrap().flatten();
    let videos: Vec<u64> = videos
        .filter(|f| f.path().extension().is_some_and(|e| e == "mkv"))
        .map(|f| f.metadata().unwrap().len())
        .collect();
    assert!(
        videos.len() == 2 && videos.iter().all(|len| *len > 10_000),
        "{videos:?}"
    );

    // --- With a delay there is one quality, and Twitch isn't asked ----------------
    profile.destinations.clear();
    profile.stream.delay_secs = 3;
    app.apply(&profile);
    let asked_before = asked();
    app.start("live with a delay");
    app.keyframes("one delayed quality", &main, 1, 3);
    let delayed = main.publishers().last().unwrap().clone();
    assert_eq!((delayed.key.as_str(), delayed.tracks[0].metrics), (KEY, 0));
    assert!(app.noticed("stream delay"), "{:?}", app.notices);
    assert_eq!(asked(), asked_before);
    app.stop();
    profile.stream.delay_secs = 0;

    // --- Twitch's server can't be reached: the profile's gets the qualities ------
    profile.stream.server_auto = true;
    app.apply(&profile);
    say(Some(answer(&nobody, "obs_x264")));
    app.start("live at the profile's server");
    assert!(app.noticed("trying another one"), "{:?}", app.notices);
    app.keyframes("three qualities there", &main, 3, 2);
    check_qualities(main.publishers().last().unwrap());
    app.stop();
    profile.stream.server_auto = false;
    app.apply(&profile);

    // --- Every way back to one quality -------------------------------------------
    let refused = json!({ "status": { "result": "error", "html_en_us": "<p>No card</p>" } });
    let cases = [
        ("refused", Some(refused), "Twitch says: No card. Streaming"),
        ("unreachable", None, "can't be reached"),
        ("unreadable", Some(json!("<html>")), "can't be read"),
        (
            "an encoder this PC lacks",
            Some(answer(&main.url(), "obs_made_up")),
            "lacks the encoder Twitch asks for (obs_made_up)",
        ),
    ];
    for (what, answer, notice) in cases {
        say(answer);
        app.start(what);
        app.keyframes(what, &main, 1, 1);
        check_one_quality(main.publishers().last().unwrap());
        assert!(app.noticed(notice), "{what}: {:?}", app.notices);
        assert!(app.qualities.is_empty());
        app.stop();
    }

    // --- A server that takes several qualities and drops them at once ------------
    say(Some(answer(&main.url(), "obs_x264")));
    main.only_one_quality(true);
    app.notices.clear();
    app.core.send(Command::StartStreaming);
    app.until("it goes on with one quality", |a| {
        a.noticed("keeps ending the stream")
    });
    app.keyframes("one quality after that", &main, 1, 3);
    check_one_quality(main.publishers().last().unwrap());
    app.until("live", |a| matches!(a.stream, StreamState::Live { .. }));
    app.stop();
    main.only_one_quality(false);

    // --- Cancelled while Twitch is being asked -------------------------------------
    twitch.lock().unwrap().delay = Duration::from_secs(4);
    let (before, start) = (main.publishers().len(), Instant::now());
    app.core.send(Command::StartStreaming);
    app.until("asking", |a| a.stream == StreamState::Connecting);
    app.stop();
    assert!(start.elapsed() < Duration::from_secs(3));
    std::thread::sleep(Duration::from_secs(4));
    app.until("nothing comes of it", |a| a.stream == StreamState::Idle);
    assert_eq!(main.publishers().len(), before);
    twitch.lock().unwrap().delay = Duration::ZERO;

    // --- The graphics card's encoder, if there is one -------------------------------
    println!("NVENC: {}", app.nvenc);
    if app.nvenc {
        say(Some(answer(
            &main.url(),
            if cfg!(windows) {
                "obs_nvenc_h264_tex"
            } else {
                "com.apple.videotoolbox.videoencoder.ave.avc"
            },
        )));
        app.start("live with NVENC");
        app.keyframes("three qualities from NVENC", &main, 3, 4);
        assert!(!app.noticed("Enhanced"), "{:?}", app.notices);
        check_qualities(main.publishers().last().unwrap());
    } else {
        app.start("live at the end");
    }

    // Shutting down while live.
    app.core.shutdown();
    let leaked = outstanding_allocations();
    store_stream_key(PROFILE, "").unwrap();
    delete_other_destination_keys(PROFILE, &[]).unwrap();
    let _ = std::fs::remove_dir_all(&folder);
    let log = LOG.0.lock().unwrap();
    for secret in ["ownsecret", "answersecret"] {
        assert!(!log.contains(secret), "{secret} is in the log");
    }
    assert!(
        leaked <= known_leaks,
        "libobs leaked memory: {leaked} allocations"
    );
}
