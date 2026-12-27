//! Remote control's side of the core with libobs: what clients see and what
//! their actions do. Needs a Direct3D 11 GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-core --test remote -- --ignored
//!
//! No sound, camera or window: both audio channels are off. The stream goes
//! to RTMP servers of this test on 127.0.0.1.

#![cfg(windows)]

mod rtmp;

use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioSettings, Command, CommandSender, Core, CoreConfig, Destination, Event,
    Profile, SourceKind, VideoEncoder,
};
use onyxcast_obs::RuntimePaths;
use onyxcast_remote::{
    Action, Failure, ItemKind, MediaState, RecordPhase, Reply, State, StreamPhase, TransformPatch,
    status,
};
use rtmp::RtmpServer;
use serde_json::json;

struct Client {
    core: CommandSender,
    state: Arc<Mutex<(State, usize)>>,
}

impl Client {
    fn new(core: CommandSender) -> Self {
        let state = Arc::new(Mutex::new((State::default(), 0)));
        let to = Arc::clone(&state);
        core.watch(
            1,
            Arc::new(move |state| {
                let mut to = to.lock().unwrap();
                *to = (state, to.1 + 1);
            }),
        )
        .unwrap();
        Self { core, state }
    }

    fn state(&self) -> State {
        self.state.lock().unwrap().0.clone()
    }

    #[track_caller]
    fn ok(&self, action: Action) -> Reply {
        let name = format!("{action:?}");
        match self.core.act(action) {
            Ok(reply) => reply,
            Err(err) => panic!("{name}: {err:?}"),
        }
    }

    #[track_caller]
    fn refused(&self, action: Action) -> Failure {
        self.core.act(action).expect_err("must be refused")
    }

    /// The state once `is` accepts it.
    #[track_caller]
    fn until(&self, is: impl Fn(&State) -> bool) -> State {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state = self.state();
            if is(&state) {
                return state;
            }
            assert!(Instant::now() < deadline, "not so: {state:#?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
#[ignore = "needs a Direct3D 11 GPU"]
fn clients_see_and_change_the_app() {
    // obs-ffmpeg starts its muxer from the folder of the executable.
    let muxer = std::env::current_exe()
        .unwrap()
        .with_file_name("obs-ffmpeg-mux.exe");
    if !muxer.exists() {
        std::fs::copy(
            RuntimePaths::dev().bin_dir.join("obs-ffmpeg-mux.exe"),
            &muxer,
        )
        .unwrap();
    }
    let dir = std::env::temp_dir().join(format!("onyxcast-remote-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let audio = AudioSettings {
        desktop_device: AUDIO_DISABLED.into(),
        mic_device: AUDIO_DISABLED.into(),
        ..AudioSettings::default()
    };
    let (tx, rx) = mpsc::channel();
    let core = Core::spawn(
        CoreConfig {
            plugin_config_dir: Some(dir.join("plugin-config")),
            recordings_dir: dir.clone(),
            scenes_dir: Some(dir.join("scenes")),
            mixer_filters: None,
            audio,
            ..CoreConfig::default()
        },
        move |event| {
            let _ = tx.send(event);
        },
    )
    .unwrap();

    let client = Client::new(core.sender());
    let state = client.state();
    assert_eq!(state.scenes.len(), 1);
    let first = state.scenes[0].id;
    assert_eq!((state.current, state.program), (Some(first), Some(first)));
    assert!(state.scenes[0].items.is_empty() && state.inputs.is_empty());
    assert!(!state.studio && !state.transitions.is_empty());
    assert_eq!(state.collections, ["Default"]);
    assert!(state.video.base_width > 0);
    assert_eq!(state.record_dir, dir.display().to_string());

    // Nothing changes: nothing is sent.
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(client.state.lock().unwrap().1, 1);

    // --- Scenes -------------------------------------------------------------------

    client.ok(Action::CreateScene("Pause".into()));
    let state = client.state();
    assert_eq!(state.current, Some(first), "a new scene isn't shown");
    let pause = state.scenes[1].id;
    assert_eq!(state.scenes[1].name, "Pause");
    let taken = client.refused(Action::CreateScene("Pause".into()));
    assert!(taken.comment.contains("already"), "{taken:?}");
    client.ok(Action::RenameScene(pause, "Break".into()));
    assert_eq!(client.state().scenes[1].name, "Break");
    assert_eq!(
        client.refused(Action::SetProgramScene(9999)).code,
        status::RESOURCE_NOT_FOUND
    );

    // --- Sources in a scene that isn't shown ------------------------------------------

    let create = |name: &str, kind: &str, settings, enabled| Action::CreateInput {
        scene: pause,
        name: name.into(),
        kind: kind.into(),
        settings,
        enabled,
    };
    let Reply::Number(number) = client.ok(create(
        "Card",
        "color_source",
        json!({"width": 640, "height": 360}),
        true,
    )) else {
        panic!("no item number");
    };
    client.ok(create("Clip", "ffmpeg_source", json!({}), false));
    let state = client.state();
    let items = &state.scenes[1].items;
    assert_eq!(items.len(), 2);
    let (card, clip) = (&items[0], &items[1]);
    assert_eq!(
        (card.number, card.enabled, clip.enabled),
        (number, true, false)
    );
    assert!(matches!(&card.kind, ItemKind::Input(kind) if kind == "color_source_v3"));
    assert!(state.scenes[0].items.is_empty());
    let input = |state: &State, name: &str| {
        (state.inputs.iter().find(|i| i.name == name).cloned()).expect("the input")
    };
    let (of_card, of_clip) = (input(&state, "Card"), input(&state, "Clip"));
    assert_eq!(of_card.uuid, card.uuid);
    assert_eq!(of_card.unversioned_kind, "color_source");
    assert!(of_card.audio.is_none() && of_card.media.is_none());
    assert!(of_card.settings.contains("640"), "{}", of_card.settings);
    let audio = of_clip.audio.expect("sound");
    assert!(!audio.muted && audio.volume == 1.0 && audio.tracks == 1 && !audio.monitor);
    assert!(of_clip.media.is_some());
    assert_eq!(
        client
            .refused(create("X", "no_such_kind", json!({}), true))
            .code,
        status::INVALID_INPUT_KIND
    );

    let (card, clip) = (card.id, clip.id);
    client.ok(Action::SetItemIndex(card, 1));
    client.ok(Action::SetItemEnabled(card, false));
    client.ok(Action::SetItemLocked(card, true));
    client.ok(Action::SetItemBlend(card, 4));
    client.ok(Action::SetItemTransform(
        card,
        TransformPatch {
            x: Some(100.0),
            scale_x: Some(0.5),
            crop_left: Some(4),
            ..TransformPatch::default()
        },
    ));
    let state = client.state();
    let items = &state.scenes[1].items;
    assert_eq!([items[0].id, items[1].id], [clip, card]);
    let moved = &items[1];
    assert!(!moved.enabled && moved.locked);
    assert_eq!([items[0].blend, moved.blend], [0, 4]);
    let t = &moved.transform;
    assert_eq!((t.x, t.y, t.scale_x, t.crop_left), (100.0, 0.0, 0.5, 4));
    client.ok(Action::SetItemEnabled(card, true));

    // The same source in the other scene.
    let Reply::Number(_) = client.ok(Action::AddItem {
        scene: first,
        source: "Card".into(),
        enabled: true,
    }) else {
        panic!("no item number");
    };
    let state = client.state();
    assert_eq!(state.scenes[0].items[0].uuid, state.scenes[1].items[1].uuid);
    assert_eq!(state.inputs.len(), 2, "each source once");

    // --- Settings, sound, media ---------------------------------------------------------

    let set = |settings, overlay| Action::SetInputSettings {
        name: "Card".into(),
        settings,
        overlay,
    };
    client.ok(set(json!({"color": 4278190335_u32}), true));
    let settings = input(&client.state(), "Card").settings;
    assert!(settings.contains("640") && settings.contains("4278190335"));
    client.ok(set(json!({"width": 320, "height": 180}), false));
    let settings = input(&client.state(), "Card").settings;
    assert!(settings.contains("320") && !settings.contains("4278190335"));

    // Hidden, and so not in the mixer.
    client.ok(Action::SetMuted("Clip".into(), true));
    client.ok(Action::SetMonitor("Clip".into(), true));
    client.ok(Action::SetVolume("Clip".into(), 0.5));
    client.ok(Action::SetTracks("Clip".into(), 0b101));
    client.ok(Action::SetSyncOffset("Clip".into(), -80));
    let audio = input(&client.state(), "Clip").audio.unwrap();
    assert_eq!(audio.sync_offset_ms, -80);
    assert!(
        audio.muted && audio.monitor && audio.tracks == 0b101,
        "{audio:?}"
    );
    assert!((audio.volume - 0.5).abs() < 0.001, "{audio:?}");
    // Shown, and in the mixer.
    client.ok(Action::SetProgramScene(pause));
    client.ok(Action::SetItemEnabled(clip, true));
    client.ok(Action::SetVolume("Clip".into(), 0.25));
    client.ok(Action::SetMonitor("Clip".into(), false));
    client.ok(Action::SetSyncOffset("Clip".into(), 250));
    let audio = input(&client.state(), "Clip").audio.unwrap();
    assert!(audio.muted && !audio.monitor, "{audio:?}");
    assert_eq!(audio.sync_offset_ms, 250);
    assert!((audio.volume - 0.25).abs() < 0.001, "{audio:?}");
    let media = client.ok(Action::MediaStatus("Clip".into()));
    assert!(
        matches!(media, Reply::Media { state, .. } if state != MediaState::Playing),
        "{media:?}"
    );

    // --- Filters --------------------------------------------------------------------------

    let filter = |name: &str, kind: &str| Action::CreateFilter {
        source: "Card".into(),
        filter: name.into(),
        kind: kind.into(),
        settings: json!({"opacity": 0.5}),
    };
    client.ok(filter("Dim", "color_filter_v2"));
    client.ok(filter("Crop", "crop_filter"));
    let names = |state: &State| -> Vec<String> {
        let filters = input(state, "Card").filters;
        filters.into_iter().map(|f| f.name).collect()
    };
    assert_eq!(names(&client.state()), ["Dim", "Crop"]);
    client.ok(Action::SetFilterIndex {
        source: "Card".into(),
        filter: "Crop".into(),
        index: 0,
    });
    client.ok(Action::SetFilterEnabled {
        source: "Card".into(),
        filter: "Dim".into(),
        enabled: false,
    });
    client.ok(Action::RenameFilter {
        source: "Card".into(),
        filter: "Dim".into(),
        new: "Darker".into(),
    });
    let state = client.state();
    assert_eq!(names(&state), ["Crop", "Darker"]);
    let darker = &input(&state, "Card").filters[1];
    assert!(!darker.enabled && darker.settings.contains("0.5"));
    client.ok(Action::RemoveFilter {
        source: "Card".into(),
        filter: "Crop".into(),
    });
    assert_eq!(names(&client.state()), ["Darker"]);
    // An audio filter doesn't fit a colour.
    assert_eq!(
        client.refused(filter("Gain", "gain_filter")).code,
        status::INVALID_FILTER_KIND
    );

    // --- Lookups ----------------------------------------------------------------------------

    let Reply::Kinds(kinds) = client.ok(Action::Kinds) else {
        panic!("no kinds");
    };
    let color = ("color_source_v3".to_owned(), "color_source".to_owned());
    assert!(kinds.inputs.contains(&color), "{:?}", kinds.inputs);
    assert!(kinds.filters.iter().any(|f| f == "crop_filter"));
    assert!(kinds.transitions.iter().any(|t| t == "fade_transition"));
    let defaults = client.ok(Action::DefaultSettings("color_source_v3".into()));
    assert!(matches!(&defaults, Reply::Json(json) if json["width"].is_number()));
    let Reply::Stats(stats) = client.ok(Action::Stats) else {
        panic!("no stats");
    };
    assert!(stats.fps > 1.0 && stats.memory_mb > 1.0 && stats.disk_free_mb > 1.0);
    assert!(stats.render_total > 0, "{stats:?}");
    let service = client.ok(Action::StreamService);
    assert!(matches!(&service, Reply::Json(json) if json["type"].is_string()));

    // A red card, scaled down.
    client.ok(set(
        json!({"color": 4278190335_u32, "width": 320, "height": 180}),
        false,
    ));
    client.ok(Action::RemoveFilter {
        source: "Card".into(),
        filter: "Darker".into(),
    });
    std::thread::sleep(Duration::from_millis(200));
    let shot = Action::Screenshot {
        source: "Card".into(),
        width: Some(160),
        height: None,
    };
    let Reply::Picture {
        width,
        height,
        rgba,
    } = client.ok(shot)
    else {
        panic!("no picture");
    };
    assert_eq!((width, height, rgba.len()), (160, 90, 160 * 90 * 4));
    let middle = &rgba[(45 * 160 + 80) * 4..][..4];
    assert!(
        middle[0] > 250 && middle[1] < 5 && middle[2] < 5,
        "{middle:?}"
    );
    // A scene too.
    let shot = client.ok(Action::Screenshot {
        source: "Break".into(),
        width: None,
        height: Some(108),
    });
    assert!(matches!(shot, Reply::Picture { height: 108, .. }));

    // The app's own screenshot of the program still works beside it.
    core.send(Command::Screenshot);
    client.ok(Action::Sync);
    let deadline = Instant::now() + Duration::from_secs(5);
    let saved = || {
        let files = std::fs::read_dir(&dir).unwrap().flatten();
        files
            .filter(|f| f.path().extension().is_some_and(|e| e == "png"))
            .count()
            == 1
    };
    while !saved() {
        assert!(Instant::now() < deadline, "no screenshot of the program");
        std::thread::sleep(Duration::from_millis(20));
    }

    // --- Transitions and studio mode -----------------------------------------------------------

    let fade = client
        .state()
        .transitions
        .iter()
        .find(|t| !t.fixed)
        .unwrap()
        .name
        .clone();
    client.ok(Action::SelectTransition(fade.clone()));
    client.ok(Action::SetTransitionDuration(700));
    let state = client.state();
    assert_eq!(state.transitions[state.transition].name, fade);
    assert_eq!(state.transition_ms, 700);
    client.ok(Action::SetProgramScene(first));
    client.until(|s| s.transitioning.is_some() && s.program == Some(first));
    client.until(|s| s.transitioning.is_none());

    core.send(Command::SetStudioMode(true));
    client.until(|s| s.studio);
    client.ok(Action::SetPreviewScene(pause));
    let state = client.state();
    assert_eq!((state.current, state.program), (Some(pause), Some(first)));
    client.ok(Action::StudioTransition);
    assert_eq!(client.state().program, Some(pause));
    client.ok(Action::SetPreviewScene(pause));
    client.ok(Action::SetProgramScene(first));
    let state = client.state();
    assert_eq!((state.current, state.program), (Some(pause), Some(first)));
    core.send(Command::SetStudioMode(false));
    client.until(|s| !s.studio);

    // --- Recording --------------------------------------------------------------------------------

    client.ok(Action::SetRecording(true));
    let state = client.until(|s| s.record.phase == RecordPhase::Recording);
    assert!(
        state.record.path.contains("onyxcast-remote-"),
        "{:?}",
        state.record
    );
    std::thread::sleep(Duration::from_millis(1500));
    client.ok(Action::SetRecordingPaused(true));
    assert_eq!(client.state().record.phase, RecordPhase::Paused);
    client.ok(Action::SetRecordingPaused(false));
    let Reply::Stats(stats) = client.ok(Action::Stats) else {
        panic!("no stats");
    };
    assert!(stats.record.duration > Duration::from_secs(1), "{stats:?}");
    assert!(stats.output_total > 0, "{stats:?}");
    std::thread::sleep(Duration::from_millis(500));
    client.ok(Action::SetRecording(false));
    let state = client.until(|s| s.record.phase == RecordPhase::Idle);
    assert!(std::path::Path::new(&state.record.path).exists());

    // Without a stream key the app can't go live, and says why.
    let no_key = client.refused(Action::SetStreaming(true));
    assert_eq!(no_key.code, status::RESOURCE_ACTION_FAILED);
    println!("go live without a key: {}", no_key.comment);

    // --- One stream to several destinations --------------------------------------------------------

    let mut main = RtmpServer::start();
    let second = RtmpServer::start();
    let mut profile = Profile::default();
    profile.encoder.video = VideoEncoder::X264;
    profile.encoder.video_bitrate_kbps = 800;
    profile.encoder.keyframe_secs = 1;
    profile.stream.server = main.url();
    profile.stream.reconnect_retries = 0;
    profile.destinations = vec![Destination {
        name: "Second".into(),
        enabled: true,
        server: second.url(),
        ..Destination::new()
    }];
    core.send(Command::ApplyProfile {
        name: "onyxcast-remote-test".into(),
        profile: Box::new(profile),
    });
    client.until(|s| s.profile == "onyxcast-remote-test");
    client.ok(Action::SetStreaming(true));
    assert_eq!(client.state().stream, StreamPhase::Connecting);
    client.until(|s| s.stream == StreamPhase::Live);
    let wait = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    wait("both get video", &|| {
        main.video() > 30 && second.video() > 30
    });
    let counters = || {
        // They are read again after a second at most.
        std::thread::sleep(Duration::from_secs(1));
        match client.ok(Action::Stats) {
            Reply::Stats(stats) => stats.stream,
            other => panic!("no stats: {other:?}"),
        }
    };
    let before = counters();
    assert!(before.bytes > 0 && before.duration > Duration::ZERO);
    // The main destination ends; the stream goes on with the other.
    main.close();
    let seen = second.video();
    wait("the second goes on", &|| second.video() > seen + 60);
    assert_eq!(client.state().stream, StreamPhase::Live);
    let after = counters();
    assert!(
        after.bytes > 0 && after.duration > before.duration,
        "{after:?}"
    );
    client.ok(Action::SetStreaming(false));
    client.until(|s| s.stream == StreamPhase::Idle);

    // --- What the app itself does is seen, and removing ---------------------------------------------

    core.send(Command::AddSource(SourceKind::Text));
    client.until(|s| s.inputs.len() == 3);
    client.ok(Action::RemoveInput("Card".into()));
    let state = client.state();
    assert!(!state.inputs.iter().any(|i| i.name == "Card"));
    assert!((state.scenes.iter().flat_map(|s| &s.items)).all(|i| i.name != "Card"));
    client.ok(Action::RemoveScene(pause));
    assert_eq!(client.state().scenes.len(), 1);
    let last = client.refused(Action::RemoveScene(first));
    assert!(last.comment.contains("last scene"), "{last:?}");

    core.send(Command::SwitchCollection("Other".into()));
    let state = client.until(|s| s.collection == "Other");
    assert_eq!(state.collections, ["Default", "Other"]);

    // Nobody listens any more; a late goodbye of somebody else is ignored.
    client.core.unwatch(7);
    client.ok(Action::Sync);
    client.ok(Action::CreateScene("Heard".into()));
    assert_eq!(client.state().scenes.len(), 2);
    client.core.unwatch(1);
    client.ok(Action::CreateScene("Unheard".into()));
    assert_eq!(client.state().scenes.len(), 2);

    let failed = rx.try_iter().any(|e| matches!(e, Event::Failed(_)));
    assert!(!failed);
    let commands = core.sender();
    core.shutdown();
    assert_eq!(commands.act(Action::Sync), Err(Failure::not_ready()));
    let _ = std::fs::remove_dir_all(&dir);
}
