//! The soundboard's sounds (`docs/concept.md` §5.54), on an output channel
//! of their own and in no scene of the user's: a source for each that
//! plays, and nothing at all while none does.

use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use onyxcast_obs::{Context, Data, MediaState, Scene, SceneItem, Source};

use super::Engine;
use crate::{BoardSound, Event, SoundboardSettings};

/// Next to the one of the viewers' sounds.
const BOARD_CHANNEL: u32 = 12;
/// How often the core looks whether a sound is over.
const LOOK: Duration = Duration::from_millis(100);
/// The last of a sound is still on its way when its file is read.
const TAIL: Duration = Duration::from_millis(500);
/// How long a sound may take to begin: disks can be asleep.
const BEGINS: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct Soundboard {
    settings: SoundboardSettings,
    /// Only while something plays.
    scene: Option<Scene>,
    playing: Vec<Playing>,
    /// As last told.
    told: Vec<u32>,
}

struct Playing {
    sound: BoardSound,
    source: Source,
    item: SceneItem,
    /// When it was pressed.
    since: Instant,
    over: Option<Instant>,
}

impl Playing {
    fn new(ctx: &Context, scene: &Scene, sound: &BoardSound) -> Result<Self, String> {
        let settings = Data::new()
            .set_bool("is_local_file", true)
            .set_string("local_file", &sound.file.to_string_lossy())
            .set_bool("looping", sound.repeats)
            .set_bool("restart_on_activate", true)
            // It would close the file at its end, and with it goes the
            // length that tells a sound from a broken file.
            .set_bool("close_when_inactive", false);
        let source = (ctx.create_private_source("ffmpeg_source", "soundboard sound", &settings))
            .map_err(|e| e.to_string())?;
        let item = scene.add(&source).map_err(|e| e.to_string())?;
        // A file with a picture is only to be heard.
        item.place(-100_000.0, -100_000.0, onyxcast_obs::align::BOTTOM);
        Ok(Self {
            sound: sound.clone(),
            source,
            item,
            since: Instant::now(),
            over: None,
        })
    }

    fn set_loudness(&self, board: &SoundboardSettings) {
        self.source.set_volume(board.loudness(&self.sound));
        self.source.set_monitoring(board.heard);
    }

    /// It played to its end, or never will.
    fn is_done(&self) -> bool {
        match self.source.media_state() {
            Some(MediaState::Ended | MediaState::Error) => true,
            // libobs begins it with the next picture, and says it plays also
            // when it couldn't open the file.
            _ => self.is_empty() && self.since.elapsed() > BEGINS,
        }
    }

    /// The file isn't open, or it is nothing that can be played.
    fn is_empty(&self) -> bool {
        self.source.media_time().0 == 0
    }
}

impl Soundboard {
    pub(super) fn look_in(&self) -> Option<Duration> {
        (!self.playing.is_empty()).then_some(LOOK)
    }

    /// Stops the sounds that `which` takes.
    fn stop(&mut self, which: impl Fn(&Playing) -> bool) {
        self.playing.retain(|p| {
            let stops = which(p);
            if stops {
                p.item.remove();
            }
            !stops
        });
    }
}

impl Engine<'_> {
    /// [`crate::Command::SetSoundboard`].
    pub(super) fn set_soundboard(&mut self, settings: SoundboardSettings) {
        let board = &mut self.soundboard;
        board.settings = settings;
        let settings = &board.settings;
        for playing in &mut board.playing {
            if let Some(new) = settings.get(playing.sound.id) {
                playing.sound.volume = new.volume;
                playing.set_loudness(settings);
            }
        }
        // One that is gone or another file by now ends; so does one that
        // was to repeat and isn't any more, or the other way round: libobs
        // would begin it anew.
        let settings = settings.clone();
        board.stop(|p| {
            (settings.get(p.sound.id))
                .is_none_or(|new| new.file != p.sound.file || new.repeats != p.sound.repeats)
        });
    }

    /// [`crate::Command::PressSound`].
    pub(super) fn press_sound(&mut self, id: u32) {
        let Some(sound) = self.soundboard.settings.get(id).cloned() else {
            return;
        };
        let plays = |p: &Playing| p.sound.id == id && p.over.is_none();
        let played = self.soundboard.playing.iter().any(plays);
        self.soundboard.stop(|p| p.sound.id == id);
        if played && !sound.starts_over {
            return;
        }
        if !sound.file.is_file() {
            self.notice(tr!(
                "The sound “{0}” can't play: its file is gone",
                sound.name
            ));
            return;
        }
        match self.play_sound(&sound) {
            Ok(()) => log::info!("sound {id} of the soundboard plays"),
            Err(err) => self.notice(tr!("The sound “{0}” can't play: {1}", sound.name, err)),
        }
    }

    fn play_sound(&mut self, sound: &BoardSound) -> Result<(), String> {
        let board = &mut self.soundboard;
        let scene = match board.scene.take() {
            Some(scene) => scene,
            None => {
                let scene = (self.ctx.create_private_scene("Onyxcast soundboard"))
                    .map_err(|e| e.to_string())?;
                self.ctx.set_output_source(BOARD_CHANNEL, Some(&scene));
                scene
            }
        };
        let playing = Playing::new(&self.ctx, &scene, sound);
        board.scene = Some(scene);
        let playing = playing?;
        playing.set_loudness(&board.settings);
        board.playing.push(playing);
        Ok(())
    }

    /// [`crate::Command::StopSounds`]; also before libobs goes.
    pub(super) fn stop_sounds(&mut self) {
        self.soundboard.stop(|_| true);
        self.run_soundboard();
    }

    /// Runs before the core sleeps: clears away what is over, and tells
    /// what plays if that changed.
    pub(super) fn run_soundboard(&mut self) {
        let now = Instant::now();
        let mut broken = Vec::new();
        for playing in &mut self.soundboard.playing {
            if playing.over.is_none() && playing.is_done() {
                playing.over = Some(now);
                if playing.is_empty() {
                    broken.push(playing.sound.name.clone());
                }
            }
        }
        for name in broken {
            self.notice(tr!("The file of the sound “{0}” can't be played", name));
        }
        let board = &mut self.soundboard;
        board.stop(|p| p.over.is_some_and(|over| now - over >= TAIL));
        if board.playing.is_empty() && board.scene.take().is_some() {
            self.ctx.set_output_source(BOARD_CHANNEL, None);
        }
        let plays: Vec<u32> = (board.playing.iter())
            .filter(|p| p.over.is_none())
            .map(|p| p.sound.id)
            .collect();
        if board.told != plays {
            board.told.clone_from(&plays);
            self.emit(Event::SoundsPlay(plays));
        }
    }
}
