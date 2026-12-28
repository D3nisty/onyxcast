//! Streaming to several destinations at once, through commands and events,
//! to RTMP servers of this test on 127.0.0.1: two at once, one refusing the
//! connection or the key, one dropping mid-stream, all dropping, stopping
//! one and stopping all. No audio device is opened. Needs a Direct3D 11
//! GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test multistream -- --ignored --nocapture
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

mod rtmp;

use std::net::TcpListener;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioChannel, AudioSettings, Command, Core, CoreConfig, Destination,
    DestinationInfo, DestinationState, Event, MAIN_DESTINATION, Profile, Stats, StreamState,
    VideoEncoder, delete_other_destination_keys, store_destination_key, store_stream_key,
};
use onyxcast_obs::outstanding_allocations;
use rtmp::RtmpServer;

const TIMEOUT: Duration = Duration::from_secs(30);
/// A profile name only this test uses, so its stream keys can't clash.
const PROFILE: &str = "onyxcast-multistream-test";

/// The core and what its events last said.
struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    stream: StreamState,
    /// Every state the stream went through since the last look.
    history: Vec<StreamState>,
    destinations: Vec<DestinationInfo>,
    stats: Stats,
    notices: Vec<String>,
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
                Event::Stream(state) => {
                    self.history.push(state.clone());
                    self.stream = state;
                }
                Event::Destinations(list) => self.destinations = list,
                Event::Stats(stats) => self.stats = stats,
                Event::Notice(text) => {
                    println!("notice: {text}");
                    self.notices.push(text);
                }
                _ => {}
            }
        }
    }

    fn state(&self, id: &str) -> Option<&DestinationState> {
        (self.destinations.iter().find(|d| d.id == id)).map(|d| &d.state)
    }

    fn is_live(&self, id: &str) -> bool {
        matches!(self.state(id), Some(DestinationState::Live { .. }))
    }

    fn failure(&self, id: &str) -> Option<&str> {
        match self.state(id) {
            Some(DestinationState::Failed(why)) => Some(why),
            _ => None,
        }
    }

    /// Waits until `server`'s latest publisher got more video.
    #[track_caller]
    fn gets_video(&mut self, what: &str, server: &RtmpServer) {
        let before = server.video();
        self.until(what, |_| server.video() > before + 20);
    }
}

fn destination(name: &str, server: String, enabled: bool) -> Destination {
    Destination {
        name: name.into(),
        enabled,
        server,
        ..Destination::new()
    }
}

#[test]
#[ignore = "needs a GPU"]
fn several_destinations() {
    let folder = std::env::temp_dir().join(format!("onyxcast-multi-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    // rtmp-services leaks one allocation the first time it fills an empty
    // cache folder (upstream bug).
    let known_leaks = 1;

    let main = RtmpServer::start();
    let mut second = RtmpServer::start();
    let mut third = RtmpServer::start();
    let refusing = RtmpServer::start();
    refusing.refuse_keys(true);
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let nobody = format!("rtmp://{}/live", closed.local_addr().unwrap());
    drop(closed);

    let mut profile = Profile::default();
    profile.encoder.video = VideoEncoder::X264;
    profile.encoder.video_bitrate_kbps = 800;
    profile.encoder.keyframe_secs = 1;
    profile.video.output_width = 640;
    profile.video.output_height = 360;
    profile.video.fps = 30;
    profile.stream.server = main.url();
    profile.stream.reconnect_retries = 3;
    profile.stream.reconnect_delay_secs = 1;
    profile.destinations = vec![
        destination("Second", second.url(), true),
        destination("Nobody", nobody, true),
        destination("Wrong key", refusing.url(), true),
        destination("Third", third.url(), false),
        // A platform without its key: says so instead of connecting.
        Destination {
            service: Some("Kick".into()),
            ..destination("", third.url(), true)
        },
    ];
    let ids: Vec<String> = profile.destinations.iter().map(|d| d.id.clone()).collect();
    let [second_id, nobody_id, wrong_id, third_id, keyless_id] = &ids[..] else {
        unreachable!()
    };
    store_stream_key(PROFILE, "main-key").unwrap();
    store_destination_key(PROFILE, second_id, "second-key").unwrap();
    store_destination_key(PROFILE, third_id, "third-key").unwrap();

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
        history: Vec::new(),
        destinations: Vec::new(),
        stats: Stats::default(),
        notices: Vec::new(),
    };

    // --- Go live: two get the stream, the failing ones don't stop them ------
    app.core.send(Command::StartStreaming);
    app.until("two are live, the others failed", |a| {
        a.is_live(MAIN_DESTINATION)
            && a.is_live(second_id)
            && a.failure(nobody_id).is_some()
            && a.failure(wrong_id).is_some()
    });
    assert!(matches!(app.stream, StreamState::Live { .. }));
    assert_eq!(app.destinations.len(), 6, "{:#?}", app.destinations);
    assert_eq!(app.destinations[0].name, "Main stream");
    let why = app.failure(nobody_id).unwrap();
    assert!(why.contains("could not connect"), "{why}");
    let why = app.failure(wrong_id).unwrap();
    assert!(why.contains("stream key"), "{why}");
    let why = app.failure(keyless_id).unwrap();
    assert!(why.contains("enter its stream key"), "{why}");
    assert_eq!(app.state(third_id), Some(&DestinationState::Off));
    app.gets_video("the main server gets video", &main);
    app.gets_video("the second server gets video", &second);
    for (server, key) in [(&main, "main-key"), (&second, "second-key")] {
        let publishers = server.publishers();
        assert_eq!(publishers.len(), 1);
        let p = &publishers[0];
        assert_eq!((p.app.as_str(), p.key.as_str()), ("live", key));
        assert!(p.headers && p.starts_with_keyframe && p.steady, "{p:?}");
        assert!(p.audio > 20, "{p:?}");
    }
    app.until("both have counters", |a| a.stats.destinations.len() == 2);
    assert_eq!(app.stats.destinations[1].name, "Second");
    assert!(app.stats.destinations[1].stats.total_bytes > 0);
    assert!(app.stats.stream.is_some());
    println!("live: {:#?}", app.stats.destinations);

    // --- One drops and comes back; the other never notices -------------------
    app.history.clear();
    second.drop_connections();
    app.until("the second reconnects", |a| {
        a.state(second_id) == Some(&DestinationState::Reconnecting)
    });
    app.until("the second is back", |a| a.is_live(second_id));
    app.gets_video("the second gets video again", &second);
    assert_eq!(second.publishers().len(), 2);
    assert!(second.publishers()[1].starts_with_keyframe);
    assert_eq!(main.publishers().len(), 1, "the main one stayed connected");
    assert!(app.history.is_empty(), "{:?}", app.history);

    // --- It goes away for good -----------------------------------------------
    second.close();
    app.until("the second fails", |a| a.failure(second_id).is_some());
    assert!(app.is_live(MAIN_DESTINATION));
    assert!(app.notices.iter().any(|n| n.starts_with("Second stopped:")));
    app.gets_video("the main one goes on", &main);

    // --- Starting and stopping one while live ----------------------------------
    app.core.send(Command::StartDestination(third_id.clone()));
    app.until("the third is live", |a| a.is_live(third_id));
    app.gets_video("the third gets video", &third);
    let p = &third.publishers()[0];
    assert!(p.starts_with_keyframe && p.headers && p.steady, "{p:?}");
    app.core.send(Command::StopDestination(third_id.clone()));
    app.until("the third is off", |a| {
        a.state(third_id) == Some(&DestinationState::Off)
    });
    app.until("the third was let go", |_| !third.publishers()[0].open);
    app.gets_video("the main one goes on", &main);

    // --- All drop at different moments (a network dropout) ----------------------
    // The main one tries again while the third is still connected, which
    // then drops: without the encoders being held, the main one's would be
    // shut down under it.
    app.core.send(Command::StartDestination(third_id.clone()));
    app.until("the third is live again", |a| a.is_live(third_id));
    for _ in 0..3 {
        let (mains, thirds) = (main.publishers().len(), third.publishers().len());
        main.drop_connections();
        std::thread::sleep(Duration::from_millis(980));
        third.drop_connections();
        app.until("both connected again", |_| {
            main.publishers().len() > mains && third.publishers().len() > thirds
        });
        app.gets_video("the main one is back", &main);
        app.gets_video("the third is back", &third);
        app.until("both are live", |a| {
            a.is_live(MAIN_DESTINATION) && a.is_live(third_id)
        });
    }

    // --- Stopping the main one leaves the third --------------------------------
    app.core
        .send(Command::StopDestination(MAIN_DESTINATION.into()));
    app.until("the main one is off", |a| {
        a.state(MAIN_DESTINATION) == Some(&DestinationState::Off)
    });
    assert!(matches!(app.stream, StreamState::Live { .. }));
    app.gets_video("the third goes on", &third);
    app.core
        .send(Command::StartDestination(MAIN_DESTINATION.into()));
    app.until("the main one is live again", |a| {
        a.is_live(MAIN_DESTINATION)
    });
    app.gets_video("the main one gets video again", &main);

    // --- One removed in the settings stops; video waits for the end --------------
    profile.destinations.retain(|d| d.id != *third_id);
    profile.video.fps = 60;
    app.core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile.clone()),
    });
    app.until("the removed one leaves", |a| a.state(third_id).is_none());
    assert!(app.is_live(MAIN_DESTINATION));
    app.until("video changes wait", |a| {
        a.notices.iter().any(|n| n.contains("apply when"))
    });

    // --- Stopping all --------------------------------------------------------------
    third.close();
    let third = RtmpServer::start();
    profile.destinations = vec![destination("Third", third.url(), true)];
    app.core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile.clone()),
    });
    let new_id = profile.destinations[0].id.clone();
    app.core.send(Command::StartDestination(new_id.clone()));
    app.until("the new one is live", |a| a.is_live(&new_id));
    app.gets_video("the new one gets video", &third);
    app.history.clear();
    app.notices.clear();
    app.core.send(Command::StopStreaming);
    app.until("the stream is over", |a| a.stream == StreamState::Idle);
    app.until("the list is empty", |a| a.destinations.is_empty());
    assert_eq!(app.history, [StreamState::Stopping, StreamState::Idle]);
    assert_eq!(app.notices, ["Stream ended"]);
    app.until("both servers were let go", |_| {
        main.publishers().iter().all(|p| !p.open) && third.publishers().iter().all(|p| !p.open)
    });

    // --- Only the main one again, and a delay cancelled while it connects ----------
    profile.destinations.clear();
    app.core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile.clone()),
    });
    app.core.send(Command::StartStreaming);
    app.until("live alone", |a| {
        matches!(a.stream, StreamState::Live { .. })
    });
    app.gets_video("the main one gets video", &main);
    assert!(app.destinations.is_empty(), "nothing to tell apart");
    app.core.send(Command::StopStreaming);
    app.until("over", |a| a.stream == StreamState::Idle);

    let third_new = destination("Third", third.url(), true);
    profile.destinations = vec![third_new];
    profile.stream.delay_secs = 3;
    app.core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile.clone()),
    });
    app.core.send(Command::StartStreaming);
    app.until("connecting", |a| a.stream == StreamState::Connecting);
    let cancelled = Instant::now();
    app.core.send(Command::StopStreaming);
    app.until("cancelled", |a| a.stream == StreamState::Idle);
    assert!(cancelled.elapsed() < Duration::from_secs(3));

    // --- "At once" still leaves the encoders the time to stop -----------------------
    // libobs gives up for good when it tries again before they have.
    profile.stream.delay_secs = 0;
    profile.stream.reconnect_delay_secs = 0;
    app.core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile.clone()),
    });
    app.core.send(Command::StartStreaming);
    app.until("live again", |a| a.is_live(MAIN_DESTINATION));
    for _ in 0..3 {
        let mains = main.publishers().len();
        main.drop_connections();
        app.until("connected at once", |_| main.publishers().len() > mains);
        app.gets_video("the main one is back", &main);
    }
    app.core.send(Command::StopStreaming);
    app.until("over", |a| a.stream == StreamState::Idle);
    profile.stream.delay_secs = 3;
    app.core.send(Command::ApplyProfile {
        name: PROFILE.into(),
        profile: Box::new(profile.clone()),
    });

    // --- A delayed stream to two: each gets it that much later ---------------------
    let (mains, thirds) = (main.publishers().len(), third.publishers().len());
    app.core.send(Command::StartStreaming);
    app.until("live with a delay", |a| {
        a.is_live(MAIN_DESTINATION) && a.is_live(&a.destinations[1].id.clone())
    });
    app.gets_video("the main one gets the delayed video", &main);
    app.gets_video("the third gets the delayed video", &third);
    assert_eq!(main.publishers().len(), mains + 1);
    assert_eq!(third.publishers().len(), thirds + 1);
    app.until("the delay shows", |a| {
        a.stats.destinations.len() == 2
            && a.stats.destinations.iter().all(|d| d.stats.delay_secs == 3)
    });

    // Shutting down while live ends both at once.
    app.core.shutdown();
    let leaked = outstanding_allocations();
    store_stream_key(PROFILE, "").unwrap();
    delete_other_destination_keys(PROFILE, &[]).unwrap();
    let _ = std::fs::remove_dir_all(&folder);
    assert!(
        leaked <= known_leaks,
        "libobs leaked memory: {leaked} allocations"
    );
}
