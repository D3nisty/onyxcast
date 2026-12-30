//! Saved replays in the stream, and the one in the Trim window
//! (`docs/concept.md` §5.42). Both play in sources of their own, in no
//! scene of the user's.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use onyxcast_obs::{
    Context, Data, Display, MediaCommand, MediaState, NativeWindow, Scene, SceneItem, Source,
};

use super::Engine;
use super::second::SecondPicture;
use super::upright::{Export, UprightPicture};
use crate::highlights::{Showing, Step, Tape, saved_replays};
use crate::{Clip, ClipLook, ClipPart, ClipTime, Event, UprightLook, profile};

/// The output channel clips play on: over the scenes, under the alerts.
pub(super) const CLIP_CHANNEL: u32 = 9;
/// How often a clip that plays is looked at: its end is to be on time.
const LOOK: Duration = Duration::from_millis(30);
/// How often the Trim window hears where its clip is.
const TELL: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct Highlights {
    look: ClipLook,
    player: Option<Player>,
    showing: Option<(Showing, PathBuf)>,
    /// The replay being saved is to be played, or only so many of its last
    /// milliseconds.
    after_save: Option<ClipPart>,
    last: Option<Instant>,
    pub(super) trim: Option<Trim>,
    pub(super) view: Option<Display>,
    /// The Trim window's clip as an upright video (`upright`), if it is
    /// shown as one, and how. The view lets go of it first.
    pub(super) upright: Option<UprightPicture>,
    pub(super) look_upright: UprightLook,
    /// An upright video that is being written.
    pub(super) export: Option<Export>,
}

struct Player {
    _scene: Scene,
    source: Source,
    item: SceneItem,
}

/// The clip in the Trim window. It is only seen there: nothing brings its
/// sound into the stream.
pub(super) struct Trim {
    pub(super) source: Source,
    file: PathBuf,
    pub(super) sent: ClipTime,
    told: Instant,
    /// Shows the picture it jumped to, then stops again.
    peeks: Option<Instant>,
    /// Begins again after its end, and then jumps there.
    jumps: Option<u64>,
}

impl Trim {
    /// Opens a file that ended again. The command to restart would only do
    /// so while the source is seen somewhere. Then [`Engine::view_clip`]
    /// has to show the new one.
    fn begin_again(&mut self, ctx: &Context) {
        match tape(ctx, "clip to trim", &self.file) {
            Ok(source) => self.source = source,
            Err(err) => log::warn!("cannot open a clip again: {err}"),
        }
    }

    /// Jumps and plays on from there. Whether it has a new source.
    fn play_from(&mut self, ms: u64, ctx: &Context) -> bool {
        let ended = self.source.media_state() == Some(MediaState::Ended);
        if ended {
            self.begin_again(ctx);
            self.jumps = Some(ms);
        } else {
            (self.source).set_media_time(i64::try_from(ms).unwrap_or_default());
            self.source.media_command(MediaCommand::Play);
        }
        ended
    }
}

/// Plays a file. Every clip gets a source of its own: libobs changes one
/// that plays only later, and then no longer sees that it was stopped or is
/// to play the same file again.
pub(super) fn tape(ctx: &Context, name: &str, file: &Path) -> Result<Source, String> {
    // It plays as soon as it has a file, also while nobody sees it: so it
    // can jump to where it begins first.
    let settings = Data::new()
        .set_string("local_file", &file.to_string_lossy())
        .set_bool("is_local_file", true)
        .set_bool("restart_on_activate", false)
        .set_bool("close_when_inactive", false)
        .set_bool("looping", false)
        .set_bool("hw_decode", false);
    (ctx.create_private_source("ffmpeg_source", name, &settings)).map_err(|e| e.to_string())
}

/// Puts a clip where the user wants it on a picture of this size.
pub(super) fn put_clip(item: &SceneItem, look: &ClipLook, canvas: (u32, u32)) {
    let (x, y, width, height) = look.place.on(canvas);
    item.fit_inside(width, height);
    item.place(x, y, onyxcast_obs::align::LEFT | onyxcast_obs::align::TOP);
}

impl Player {
    fn new(ctx: &Context, file: &Path) -> Result<Self, String> {
        let scene = (ctx.create_private_scene("Onyxcast highlights")).map_err(|e| e.to_string())?;
        let source = tape(ctx, "highlight", file)?;
        let item = scene.add(&source).map_err(|e| e.to_string())?;
        item.set_visible(false);
        ctx.set_output_source(CLIP_CHANNEL, Some(&scene));
        Ok(Self {
            _scene: scene,
            source,
            item,
        })
    }

    fn tape(&self) -> Tape {
        match self.source.media_state() {
            Some(MediaState::Playing | MediaState::Paused) => {
                let (length, at) = self.source.media_time();
                Tape::Runs(
                    u64::try_from(length).unwrap_or_default(),
                    u64::try_from(at).unwrap_or_default(),
                )
            }
            Some(MediaState::Opening | MediaState::Buffering) => Tape::Opening,
            _ => Tape::Ended,
        }
    }

    fn set_look(&self, look: &ClipLook, canvas: (u32, u32)) {
        put_clip(&self.item, look, canvas);
        self.source.set_volume(look.loudness());
        self.source.set_monitoring(look.heard);
    }
}

impl Highlights {
    /// How the Trim window's clip is shown upright, if it is.
    pub(super) fn upright_look(&self) -> Option<UprightLook> {
        self.upright.is_some().then_some(self.look_upright)
    }

    /// How long until something has to be looked at.
    pub(super) fn look_in(&self) -> Option<Duration> {
        let wait = self.last.map_or(LOOK, |last| {
            (last + LOOK).saturating_duration_since(Instant::now())
        });
        let busy = self.showing.is_some() || self.trim.is_some() || self.export.is_some();
        busy.then_some(wait)
    }
}

impl Engine<'_> {
    pub(super) fn set_clip_look(&mut self, look: ClipLook) {
        self.highlights.look = look;
        self.place_clip();
    }

    /// The look or the canvas changed.
    pub(super) fn place_clip(&self) {
        if let Some(player) = &self.highlights.player {
            player.set_look(
                &self.highlights.look,
                (self.video.base_width, self.video.base_height),
            );
        }
        let second = (self.vertical.iter()).chain(&self.selective.picture);
        for picture in second {
            picture.place_clip(&self.highlights.look);
        }
    }

    /// The vertical picture and the recording's own.
    fn second_pictures(&mut self) -> impl Iterator<Item = &mut SecondPicture> {
        (self.vertical.iter_mut()).chain(&mut self.selective.picture)
    }

    pub(super) fn play_clip(&mut self, clip: Clip) {
        self.stop_clip();
        if !clip.file.is_file() {
            let name = clip.file.file_name().unwrap_or(clip.file.as_os_str());
            self.notice(tr!("“{0}” is gone", name.to_string_lossy()));
            return;
        }
        match Player::new(&self.ctx, &clip.file) {
            Ok(player) => self.highlights.player = Some(player),
            Err(err) => {
                log::warn!("no player for clips: {err}");
                self.notice(tr!("The clip can't be played"));
                return;
            }
        }
        self.place_clip();
        log::info!("a clip plays");
        let showing = Showing::new(clip.part, Instant::now());
        self.emit(Event::ClipPlays(Some(clip.file.clone())));
        self.highlights.showing = Some((showing, clip.file));
    }

    pub(super) fn stop_clip(&mut self) {
        self.highlights.after_save = None;
        if self.highlights.showing.take().is_none() {
            return;
        }
        self.second_pictures().for_each(SecondPicture::end_clip);
        self.end_player();
        self.emit(Event::ClipPlays(None));
    }

    /// Also lets go of the file, so it can be deleted.
    fn end_player(&mut self) {
        if let Some(player) = self.highlights.player.take() {
            self.ctx.set_output_source(CLIP_CHANNEL, None);
            player.item.remove();
        }
    }

    /// The newest replay there is, the first in the panel.
    fn latest_replay(&self) -> Option<PathBuf> {
        let folder = profile::recordings_dir(&self.profile, &self.fallback_recordings_dir);
        saved_replays(&folder).into_iter().next().map(|r| r.file)
    }

    pub(super) fn has_replay(&self) -> bool {
        self.replay_saves() || self.latest_replay().is_some()
    }

    /// Plays the replay that is being saved or was saved last, or only its
    /// last seconds (0: all of it).
    pub(super) fn play_last_replay(&mut self, secs: u32) {
        let part = match secs {
            0 => ClipPart::All,
            secs => ClipPart::Last(u64::from(secs) * 1000),
        };
        if self.replay_saves() {
            self.stop_clip();
            self.highlights.after_save = Some(part);
        } else if let Some(file) = self.latest_replay() {
            self.play_clip(Clip { file, part });
        } else {
            self.notice(tr!("No replay is saved yet"));
        }
    }

    /// A replay was written, or couldn't be (`None`).
    pub(super) fn replay_written(&mut self, file: Option<&Path>) {
        let part = self.highlights.after_save.take();
        if let Some(file) = file {
            self.emit(Event::ReplaySaved(file.to_owned()));
            if let Some(part) = part {
                self.play_clip(Clip {
                    file: file.to_owned(),
                    part,
                });
            }
        }
    }

    /// Looks after the clips, before the core sleeps.
    pub(super) fn run_highlights(&mut self) {
        let now = Instant::now();
        if self.highlights.last.is_some_and(|last| now - last < LOOK) {
            return;
        }
        self.highlights.last = Some(now);
        self.run_trim(now);
        self.run_export(now);
        let (Some((showing, _)), Some(player)) =
            (&mut self.highlights.showing, &self.highlights.player)
        else {
            return;
        };
        match showing.step(player.tape(), now) {
            Step::Wait => {}
            Step::Jump(to) => {
                (player.source).set_media_time(i64::try_from(to).unwrap_or_default());
            }
            Step::Show => {
                player.item.set_visible(true);
                let second = (self.vertical.iter_mut()).chain(&mut self.selective.picture);
                for picture in second {
                    picture.show_clip(&player.source, &self.highlights.look);
                }
            }
            Step::End => self.stop_clip(),
            Step::Fail => {
                self.stop_clip();
                self.notice(tr!("The clip can't be played"));
            }
        }
    }

    // --- The Trim window ---------------------------------------------------------

    /// Opens a file in the Trim window's view, or lets go of it.
    pub(super) fn open_clip(&mut self, file: Option<&Path>) {
        if let Some(view) = &self.highlights.view {
            view.set_source(None);
        }
        self.highlights.trim = None;
        let Some(file) = file else {
            self.show_upright(None);
            return;
        };
        match tape(&self.ctx, "clip to trim", file) {
            Ok(source) => {
                self.highlights.trim = Some(Trim {
                    source,
                    file: file.to_owned(),
                    sent: ClipTime::default(),
                    told: Instant::now(),
                    // Only its first picture.
                    peeks: Some(Instant::now()),
                    jumps: None,
                });
                self.view_clip();
            }
            Err(err) => {
                log::warn!("cannot open a clip: {err}");
                self.notice(tr!("The clip can't be played"));
            }
        }
    }

    pub(super) fn attach_clip_view(&mut self, window: NativeWindow, width: u32, height: u32) {
        self.highlights.view = None;
        match (self.ctx).create_display(window, width, height, self.preview_background) {
            Ok(view) => {
                view.set_source_own_size(true);
                self.highlights.view = Some(view);
                self.view_clip();
            }
            Err(err) => self.notice(tr!("Preview unavailable: {0}", err)),
        }
    }

    pub(super) fn resize_clip_view(&self, width: u32, height: u32) {
        if let Some(view) = &self.highlights.view {
            view.resize(width, height);
        }
    }

    pub(super) fn detach_clip_view(&mut self) {
        self.highlights.view = None;
    }

    /// Jumps to `ms`; a clip that stands still shows the picture there.
    pub(super) fn seek_clip(&mut self, ms: u64) {
        let Some(trim) = &mut self.highlights.trim else {
            return;
        };
        let stands = !trim.sent.playing;
        let anew = trim.play_from(ms, &self.ctx);
        if stands {
            trim.peeks = Some(Instant::now());
        }
        if anew {
            self.view_clip();
        }
    }

    /// Plays the clip on, from `from` if given, or stops it.
    pub(super) fn run_clip(&mut self, plays: bool, from: Option<u64>) {
        let Some(trim) = &mut self.highlights.trim else {
            return;
        };
        trim.peeks = None;
        let mut anew = false;
        if !plays {
            trim.source.media_command(MediaCommand::Pause);
        } else if let Some(from) = from {
            anew = trim.play_from(from, &self.ctx);
        } else if trim.source.media_state() == Some(MediaState::Ended) {
            trim.begin_again(&self.ctx);
            anew = true;
        } else {
            trim.source.media_command(MediaCommand::Play);
        }
        if anew {
            self.view_clip();
        }
    }

    fn run_trim(&mut self, now: Instant) {
        let Some(trim) = &mut self.highlights.trim else {
            return;
        };
        let state = trim.source.media_state();
        let (length, at) = trim.source.media_time();
        let number = |ms: i64| u64::try_from(ms).unwrap_or_default();
        if state == Some(MediaState::Playing)
            && length > 0
            && let Some(ms) = trim.jumps.take()
        {
            (trim.source).set_media_time(i64::try_from(ms).unwrap_or_default());
            trim.peeks = trim.peeks.map(|_| now);
        }
        if let Some(since) = trim.peeks
            && trim.jumps.is_none()
            && now - since > Duration::from_millis(120)
            && state == Some(MediaState::Playing)
            && length > 0
        {
            trim.source.media_command(MediaCommand::Pause);
            trim.peeks = None;
        }
        let time = ClipTime {
            // An ended file no longer knows.
            length: if length > 0 {
                number(length)
            } else {
                trim.sent.length
            },
            at: if state == Some(MediaState::Ended) {
                trim.sent.length
            } else {
                number(at)
            },
            playing: trim.peeks.is_none() && state == Some(MediaState::Playing),
            // Nor does it know that.
            size: Some(trim.source.size())
                .filter(|(width, height)| *width > 0 && *height > 0)
                .unwrap_or(trim.sent.size),
        };
        let resized = time.size != trim.sent.size;
        let tells = resized || now - trim.told >= TELL || time.playing != trim.sent.playing;
        if time != trim.sent && tells {
            trim.sent = time;
            trim.told = now;
            self.emit(Event::ClipTime(time));
        }
        self.settle_upright();
    }

    /// Lets go of the players before libobs goes.
    pub(super) fn shut_down_highlights(&mut self) {
        self.shut_down_upright();
        self.highlights.view = None;
        self.highlights.trim = None;
        self.highlights.showing = None;
        self.second_pictures().for_each(SecondPicture::end_clip);
        self.end_player();
    }
}
