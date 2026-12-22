//! The upload test and falling back to another ingest server, through
//! commands and events, with RTMP servers of this test on 127.0.0.1. No
//! audio device is opened and nothing leaves this PC. Needs a Direct3D 11
//! GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test bandwidth -- --ignored --nocapture
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(all(windows, debug_assertions))]

#[allow(dead_code)]
mod rtmp;

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioChannel, AudioSettings, BANDWIDTH_TEST_KBPS, BandwidthTest,
    BandwidthTestState as Test, Command, Core, CoreConfig, Event, PcInfo, Profile, ServiceServer,
    StreamState, TWITCH, VideoEncoder, store_stream_key,
};
use onyxcast_obs::outstanding_allocations;
use rtmp::RtmpServer;

const TIMEOUT: Duration = Duration::from_secs(40);
/// A profile name only this test uses, so its stream key can't clash.
const PROFILE: &str = "onyxcast-bandwidth-test";
const KEY: &str = "live_1234_testkey";

struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    stream: StreamState,
    test: Option<Test>,
    progress: f32,
    pc: Option<PcInfo>,
    notices: Vec<String>,
}

impl App {
    #[track_caller]
    fn until(&mut self, what: &str, mut done: impl FnMut(&App) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done(self) {
            assert!(
                Instant::now() < deadline,
                "timed out: {what}\nstream {:?}\ntest {:?}\nnotices {:#?}",
                self.stream,
                self.test,
                self.notices
            );
            let Ok(event) = self.rx.recv_timeout(Duration::from_millis(100)) else {
                continue;
            };
            match event {
                Event::Failed(err) => panic!("core failed: {err}"),
                Event::Stream(state) => self.stream = state,
                Event::BandwidthTest(state) => {
                    if let Test::Running { progress, .. } = state {
                        assert!(progress >= self.progress, "progress went back");
                        self.progress = progress;
                    }
                    self.test = Some(state);
                }
                Event::Pc(pc) => self.pc = Some(pc),
                Event::Notice(text) => {
                    println!("notice: {text}");
                    self.notices.push(text);
                }
                _ => {}
            }
        }
    }

    fn start(&mut self, servers: &[(&str, String)]) {
        let servers: Vec<ServiceServer> = (servers.iter())
            .map(|(name, url)| ServiceServer {
                name: (*name).into(),
                url: url.clone(),
            })
            .collect();
        let test = BandwidthTest::new(Some(TWITCH), KEY, &servers).unwrap();
        (self.test, self.progress) = (None, 0.0);
        self.core.send(Command::StartBandwidthTest(Box::new(test)));
    }

    /// Lets the test run to its end; its server and result.
    #[track_caller]
    fn result(&mut self) -> (String, u32) {
        let started = Instant::now();
        self.until("the test's result", |a| {
            !matches!(
                a.test,
                None | Some(Test::Connecting { .. } | Test::Running { .. })
            )
        });
        let Some(Test::Done { server, kbps }) = self.test.clone() else {
            panic!("the test failed: {:?}", self.test);
        };
        println!("{server}: {kbps} kbit/s in {:?}", started.elapsed());
        (server, kbps)
    }
}

/// Passes one connection after another on to `target`, no faster than
/// `kbps` upwards: a slow line.
fn slow_line(target: &str, kbps: usize) -> String {
    let target = target
        .trim_start_matches("rtmp://")
        .split('/')
        .next()
        .unwrap()
        .to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("rtmp://{}/live", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for socket in listener.incoming().flatten() {
            let Ok(server) = TcpStream::connect(&target) else {
                return;
            };
            let (mut down, mut back) = (server.try_clone().unwrap(), socket.try_clone().unwrap());
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut down, &mut back);
            });
            std::thread::spawn(move || {
                let (mut socket, mut server) = (socket, server);
                let mut buffer = vec![0; 4096];
                let (started, mut sent) = (Instant::now(), 0);
                while let Ok(count @ 1..) = socket.read(&mut buffer) {
                    if server.write_all(&buffer[..count]).is_err() {
                        break;
                    }
                    sent += count;
                    let due = Duration::from_secs_f64(sent as f64 * 8.0 / 1000.0 / kbps as f64);
                    std::thread::sleep(due.saturating_sub(started.elapsed()));
                }
                let _ = server.shutdown(std::net::Shutdown::Both);
            });
        }
    });
    url
}

#[test]
#[ignore = "needs a Direct3D 11 GPU"]
fn upload_test_and_fallback() {
    let folder = std::env::temp_dir().join(format!("onyxcast-bandwidth-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug).
    let known_leaks = 1;

    let server = RtmpServer::start();
    let other = RtmpServer::start();
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let nobody = format!("rtmp://{}/live", closed.local_addr().unwrap());
    drop(closed);

    let mut profile = Profile::default();
    profile.encoder.video = VideoEncoder::X264;
    profile.encoder.video_bitrate_kbps = 800;
    profile.video.output_width = 640;
    profile.video.output_height = 360;
    profile.video.fps = 30;
    profile.stream.service = Some(TWITCH.into());
    profile.stream.server = server.url();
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
        test: None,
        progress: 0.0,
        pc: None,
        notices: Vec::new(),
    };

    // --- What the PC has ----------------------------------------------------------
    app.core.send(Command::CheckPc);
    app.until("the PC's data", |a| a.pc.is_some());
    let pc = app.pc.clone().unwrap();
    println!("{pc:#?}");
    assert!(!pc.graphics.is_empty() && pc.cpu_threads > 0);
    assert!(pc.free_disk.is_some_and(|free| free > 0));

    // --- A fast line, after a server that isn't there ---------------------------
    app.start(&[("Gone", nobody.clone()), ("Fast", server.url())]);
    assert_eq!(app.result(), ("Fast".into(), BANDWIDTH_TEST_KBPS));
    let publisher = &server.publishers()[0];
    assert_eq!(publisher.key, format!("{KEY}?bandwidthtest=true"));
    assert!(
        publisher.video > 200 && publisher.audio > 200,
        "{publisher:?}"
    );
    app.until("the test hangs up", |_| !server.publishers()[0].open);

    // --- A slow one: what gets through, not what is sent ------------------------
    app.start(&[("Slow", slow_line(&server.url(), 3000))]);
    let (_, kbps) = app.result();
    assert!((2500..=3500).contains(&kbps), "{kbps}");
    app.until("the slow test hangs up", |_| !server.publishers()[1].open);

    // --- Cancelling ends it at once ------------------------------------------------
    app.start(&[("Fast", server.url())]);
    app.until("measuring", |a| {
        matches!(a.test, Some(Test::Running { .. }))
    });
    app.core.send(Command::CancelBandwidthTest);
    app.until("cancelled", |a| a.test == Some(Test::Cancelled));
    app.until("hung up", |_| !server.publishers()[2].open);
    // New video settings, which had to wait for the test, work after it.
    profile.video.output_width = 320;
    profile.video.output_height = 180;
    app.core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile.clone()),
    });

    // --- Nobody there at all --------------------------------------------------------
    app.start(&[("Gone", nobody.clone())]);
    app.until("no server", |a| matches!(a.test, Some(Test::Failed(_))));

    // --- Going live beats the test, and there is none while live ----------------
    app.start(&[("Fast", server.url())]);
    app.until("testing", |a| matches!(a.test, Some(Test::Running { .. })));
    app.core.send(Command::StartStreaming);
    app.until("live", |a| matches!(a.stream, StreamState::Live { .. }));
    assert_eq!(app.test, Some(Test::Cancelled));
    let live = server.publishers().pop().unwrap();
    assert_eq!(live.key, KEY);
    let connections = server.publishers().len();
    app.start(&[("Fast", server.url())]);
    app.until("refused", |a| matches!(a.test, Some(Test::Failed(_))));
    assert_eq!(server.publishers().len(), connections);
    app.core.send(Command::StopStreaming);
    app.until("ended", |a| a.stream == StreamState::Idle);

    // --- The chosen ingest can't be reached: the next one gets the stream -------
    profile.stream.server = nobody.clone();
    profile.stream.other_servers = vec![nobody.clone(), other.url()];
    app.core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile.clone()),
    });
    app.notices.clear();
    app.core.send(Command::StartStreaming);
    app.until("live elsewhere", |a| {
        matches!(a.stream, StreamState::Live { .. })
    });
    app.until("video elsewhere", |_| other.video() > 20);
    assert_eq!(other.publishers()[0].key, KEY);
    assert!(app.notices.iter().any(|n| n.contains("trying another")));
    app.core.send(Command::StopStreaming);
    app.until("ended there", |a| a.stream == StreamState::Idle);

    // None left: it says why and ends.
    profile.stream.other_servers = Vec::new();
    app.core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile.clone()),
    });
    app.notices.clear();
    app.core.send(Command::StartStreaming);
    app.until("gave up", |a| {
        a.stream == StreamState::Idle && a.notices.iter().any(|n| n.contains("Stream stopped"))
    });

    // A refused key isn't tried elsewhere.
    server.refuse_keys(true);
    let before = other.publishers().len();
    profile.stream.server = server.url();
    profile.stream.other_servers = vec![other.url()];
    app.core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile.clone()),
    });
    app.notices.clear();
    app.core.send(Command::StartStreaming);
    app.until("refused key", |a| {
        a.notices.iter().any(|n| n.contains("rejected"))
    });
    assert_eq!(other.publishers().len(), before);
    server.refuse_keys(false);

    // --- Shutting down in the middle of a test -------------------------------------
    app.start(&[("Fast", server.url())]);
    app.until("testing", |a| matches!(a.test, Some(Test::Running { .. })));
    app.core.shutdown();
    let leaked = outstanding_allocations();
    store_stream_key(PROFILE, "").unwrap();
    let _ = std::fs::remove_dir_all(&folder);
    assert!(
        leaked <= known_leaks,
        "libobs leaked memory: {leaked} allocations"
    );
}
