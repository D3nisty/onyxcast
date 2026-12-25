//! Saved replays with libobs: a replay is saved, listed, played into the
//! program, opened for trimming and cut. Needs a Direct3D 11 GPU, so it is
//! ignored by default:
//!
//!     cargo test -p onyxcast-core --test highlights -- --ignored
//!
//! No sound, camera or window: both audio channels are off, and clips are
//! not monitored.

#![cfg(windows)]

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AUDIO_DISABLED, AudioSettings, Clip, ClipLook, ClipPart, ClipPlace, ClipTime, Command, Core,
    CoreConfig, Event, ReplayState, cut_video, saved_replays,
};
use onyxcast_obs::RuntimePaths;

struct App {
    core: Core,
    rx: mpsc::Receiver<Event>,
    ready: bool,
    replay: Option<ReplayState>,
    saved: Vec<PathBuf>,
    plays: Option<PathBuf>,
    time: ClipTime,
}

impl App {
    #[track_caller]
    fn until(&mut self, what: &str, is: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !is(self) {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok(event) = self.rx.recv_timeout(left) else {
                panic!("not so: {what}; {:?}, plays: {:?}", self.time, self.plays);
            };
            self.take(event);
        }
    }

    fn rest(&mut self, ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while let Ok(event) =
            (self.rx).recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            self.take(event);
        }
    }

    fn take(&mut self, event: Event) {
        match event {
            Event::Failed(err) => panic!("core failed: {err}"),
            Event::Notice(text) => println!("notice: {text}"),
            Event::Ready { .. } => self.ready = true,
            Event::Replay(state) => self.replay = Some(state),
            Event::ReplaySaved(file) => self.saved.push(file),
            Event::ClipPlays(file) => self.plays = file,
            Event::ClipTime(time) => self.time = time,
            _ => {}
        }
    }

    /// Plays a clip and returns for how long it was on.
    #[track_caller]
    fn play(&mut self, command: Command) -> Duration {
        self.core.send(command);
        self.until("a clip plays", |a| a.plays.is_some());
        let since = Instant::now();
        self.until("the clip ends", |a| a.plays.is_none());
        since.elapsed()
    }
}

#[test]
#[ignore = "needs a Direct3D 11 GPU"]
fn a_replay_is_saved_played_and_cut() {
    let dir = std::env::temp_dir().join(format!("onyxcast-highlights-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // libobs writes files through a helper it looks for beside the exe.
    let helper = std::env::current_exe().unwrap();
    let helper = helper.with_file_name("obs-ffmpeg-mux.exe");
    if !helper.exists() {
        let from = RuntimePaths::dev().bin_dir.join("obs-ffmpeg-mux.exe");
        std::fs::copy(from, &helper).unwrap();
    }
    let (tx, rx) = mpsc::channel();
    let config = CoreConfig {
        plugin_config_dir: Some(dir.join("plugin-config")),
        recordings_dir: dir.clone(),
        mixer_filters: None,
        audio: AudioSettings {
            desktop_device: AUDIO_DISABLED.into(),
            mic_device: AUDIO_DISABLED.into(),
            ..AudioSettings::default()
        },
        ..CoreConfig::default()
    };
    let core = Core::spawn(config, move |event| {
        let _ = tx.send(event);
    })
    .unwrap();
    let mut app = App {
        core,
        rx,
        ready: false,
        replay: None,
        saved: Vec::new(),
        plays: None,
        time: ClipTime::default(),
    };
    app.until("ready", |a| a.ready);
    app.core.send(Command::SetClipLook(ClipLook {
        place: ClipPlace::TopRight,
        volume: 0.5,
        heard: false,
    }));

    // Asked for while it is being written: it plays once it is there.
    app.core.send(Command::StartReplayBuffer);
    app.until("the buffer runs", |a| a.replay == Some(ReplayState::Active));
    app.rest(7000);
    app.core.send(Command::SaveReplay);
    app.until("it saves", |a| a.replay == Some(ReplayState::Saving));
    let played = app.play(Command::PlayLastReplay { secs: 2 });
    assert_eq!(app.saved.len(), 1);
    println!("its last 2 s were on for {played:?}");
    assert!((1500..4500).contains(&played.as_millis()), "{played:?}");
    app.core.send(Command::StopReplayBuffer);
    app.until("the buffer is off", |a| a.replay == Some(ReplayState::Idle));

    let list = saved_replays(&dir);
    assert_eq!(list.len(), 1);
    let file = list[0].file.clone();
    assert_eq!(file, app.saved[0]);
    assert!(list[0].bytes > 1000);

    // Stopped before its end.
    let clip = |part| {
        Command::PlayClip(Clip {
            file: file.clone(),
            part,
        })
    };
    app.core.send(clip(ClipPart::All));
    app.until("all of it plays", |a| a.plays.is_some());
    app.rest(500);
    app.core.send(Command::StopClip);
    app.until("it was stopped", |a| a.plays.is_none());
    // At once again, and another part while it plays.
    app.core.send(clip(ClipPart::All));
    app.until("it plays again", |a| a.plays.is_some());
    app.core.send(Command::StopClip);
    app.until("it was stopped again", |a| a.plays.is_none());
    let played = app.play(clip(ClipPart::Between(3000, 4500)));
    println!("1.5 s of it were on for {played:?}");
    assert!((1200..3200).contains(&played.as_millis()), "{played:?}");

    // The Trim window's: it stands at the first picture, jumps and plays.
    app.core.send(Command::OpenClip(Some(file.clone())));
    app.until("the clip is open", |a| a.time.length > 5000);
    let length = app.time.length;
    println!("the replay has {length} ms");
    app.rest(600);
    assert!(!app.time.playing && app.time.at < 1000, "{:?}", app.time);
    app.core.send(Command::SeekClip(4000));
    app.rest(800);
    println!("after a jump to 4000: {:?}", app.time);
    assert!(!app.time.playing);
    assert!((3500..4700).contains(&app.time.at), "{:?}", app.time);
    app.core.send(Command::RunClip {
        plays: true,
        from: Some(length - 1500),
    });
    app.until("it plays", |a| a.time.playing);
    app.until("it plays to its end", |a| !a.time.playing);
    // From the end back into the middle.
    app.core.send(Command::RunClip {
        plays: true,
        from: Some(2000),
    });
    app.until("it plays again", |a| a.time.playing);
    app.rest(700);
    println!("playing again from 2000: {:?}", app.time);
    assert!((2000..3800).contains(&app.time.at), "{:?}", app.time);
    app.core.send(Command::OpenClip(None));

    // Cut without encoding it again.
    let cut = dir.join("Replay cut.mkv");
    let ms = Duration::from_millis;
    let earlier = cut_video(&file, &cut, ms(3000), ms(5000)).expect("cut");
    println!("the cut begins {earlier:?} earlier");
    assert!(earlier < ms(1100));
    assert_eq!(saved_replays(&dir).len(), 2);
    app.time = ClipTime::default();
    app.core.send(Command::OpenClip(Some(cut.clone())));
    app.until("the cut is open", |a| a.time.length > 0);
    let wanted = ms(2000) + earlier;
    println!("the cut has {} ms, wanted {wanted:?}", app.time.length);
    assert!(app.time.length.abs_diff(wanted.as_millis() as u64) < 250);
    app.core.send(Command::OpenClip(None));
    app.play(Command::PlayClip(Clip {
        file: cut.clone(),
        part: ClipPart::All,
    }));

    // Between two keyframes, and in the other format.
    let whole = dir.join("Replay whole.mp4");
    cut_video(&file, &whole, ms(0), ms(60_000)).expect("as MP4");
    for from in [&file, &whole] {
        let part = from
            .with_file_name("Replay part")
            .with_extension(from.extension().unwrap());
        let earlier = cut_video(from, &part, ms(3500), ms(5000)).expect("cut between");
        app.time = ClipTime::default();
        app.core.send(Command::OpenClip(Some(part.clone())));
        app.until("the part is open", |a| a.time.length > 0);
        println!(
            "{} has {} ms and begins {earlier:?} earlier",
            part.display(),
            app.time.length
        );
        assert!((ms(300)..ms(1100)).contains(&earlier));
        let wanted = (ms(1500) + earlier).as_millis() as u64;
        assert!(app.time.length.abs_diff(wanted) < 250);
        app.core.send(Command::OpenClip(None));
        app.play(Command::PlayClip(Clip {
            file: part,
            part: ClipPart::All,
        }));
    }

    // Nothing holds the files any more.
    app.rest(500);
    std::fs::remove_file(&cut).expect("the cut is free");
    std::fs::remove_file(&file).expect("the replay is free");
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}
