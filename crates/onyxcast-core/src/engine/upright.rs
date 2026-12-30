//! Clips as upright videos (`docs/concept.md` §5.42): a canvas of its own
//! shows the sections of a clip, in the Trim window while they are chosen
//! and for the encoder while a file is written.
//!
//! Writing plays the clip once at its own speed. Its sound goes past the
//! mixer straight to the file's encoder ([`ClipSound`]), so nobody hears it.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use onyxcast_obs::{
    AsSource, Blending, BoundsKind, Canvas, ClipSound, Context, Data, Encoder, ItemLook,
    MediaCommand, MediaState, Output, Scaling, Scene, SceneItem, Source, Transform, align,
};

use super::highlights::tape;
use super::recording::{free_path, slashed};
use super::{Engine, X264, stop_reason};
use crate::upright::UprightPart;
use crate::{Event, Picture, UPRIGHT_SIZE, UprightExport, UprightLayout, UprightLook, platform};

/// How long a file may take to open.
const OPENS: Duration = Duration::from_secs(8);
/// How long a jump may take to be seen.
const JUMPS: Duration = Duration::from_millis(200);
/// The clip plays so many milliseconds before its part begins, so that it
/// runs by then. A jump lands at the last full picture before.
const BEFORE: u64 = 600;
/// Files with few full pictures play longer until then, but not forever.
const NEARS: Duration = Duration::from_secs(40);
/// More than so many milliseconds too far: it jumps back.
const TOO_FAR: u64 = 60;
/// How long the file may take to be finished.
const FINISH: Duration = Duration::from_secs(10);
/// The background is made small and larger again: that blurs it.
const BLUR: [(&str, &str); 2] = [("54x96", "area"), ("270x480", "bilinear")];
/// Black over the background, `0xAABBGGRR`.
const SHADE: i64 = 0x5900_0000;
/// The videos are compressed again where they are uploaded, so they are not
/// saved worse than this.
const QUALITY: i64 = 20;
const SOUND_KBPS: i64 = 192;
/// What an unfinished file's name begins with: the list of replays leaves
/// it out.
const UNFINISHED: &str = "Unfinished ";

const SMOOTH: ItemLook = ItemLook {
    blending: Blending::Normal,
    scaling: Scaling::Bicubic,
    srgb_off: false,
};

/// The upright picture of one clip.
pub(super) struct UprightPicture {
    /// What is drawn, the lowest first: for [`UprightLayout::Whole`] the
    /// video for the background, else the sections.
    items: Vec<SceneItem>,
    /// Around them, in a fixed place.
    others: Vec<SceneItem>,
    scenes: Vec<Scene>,
    laid: Option<UprightLayout>,
    /// The clip's size they are placed for, 0 until it is known.
    size: (u32, u32),
    canvas: Canvas,
}

impl Drop for UprightPicture {
    fn drop(&mut self) {
        self.clear();
    }
}

fn stretched(part: &UprightPart) -> Transform {
    Transform {
        x: part.place.x,
        y: part.place.y,
        scale_x: 1.0,
        scale_y: 1.0,
        alignment: align::LEFT | align::TOP,
        bounds: BoundsKind::Stretch,
        bounds_width: part.place.width,
        bounds_height: part.place.height,
        crop: part.crop,
        ..Transform::default()
    }
}

impl UprightPicture {
    pub(super) fn new(ctx: &Context, name: &str) -> Result<Self, onyxcast_obs::Error> {
        Ok(Self {
            items: Vec::new(),
            others: Vec::new(),
            scenes: Vec::new(),
            laid: None,
            size: (0, 0),
            canvas: ctx.create_canvas(name, UPRIGHT_SIZE)?,
        })
    }

    pub(super) fn canvas(&self) -> &Canvas {
        &self.canvas
    }

    fn clear(&mut self) {
        self.canvas.set_channel(0, None);
        for item in self.items.drain(..).chain(self.others.drain(..)) {
            item.remove();
        }
        self.scenes.clear();
        self.laid = None;
        self.size = (0, 0);
    }

    /// Shows `source`; after this it only has to be placed while the layout
    /// stays the same.
    fn lay(
        &mut self,
        ctx: &Context,
        source: &Source,
        layout: UprightLayout,
    ) -> Result<(), onyxcast_obs::Error> {
        self.clear();
        let scene = self.canvas.create_scene("Onyxcast upright")?;
        if layout == UprightLayout::Whole {
            let (width, height) = UPRIGHT_SIZE;
            let behind = self.canvas.create_scene("Onyxcast upright background")?;
            self.items.push(behind.add(source)?);
            if let Some(behind) = behind.as_source() {
                for (size, how) in BLUR {
                    let scale = Data::new()
                        .set_string("resolution", size)
                        .set_string("sampling", how);
                    behind.put_filter(&ctx.create_private_source("scale_filter", how, &scale)?);
                }
                let item = scene.add(&behind)?;
                item.set_look(SMOOTH);
                item.stretch_to(width, height);
                self.others.push(item);
            }
            let shade = Data::new()
                .set_int("color", SHADE)
                .set_int("width", i64::from(width))
                .set_int("height", i64::from(height));
            let shade = ctx.create_private_source("color_source_v3", "shade", &shade)?;
            self.others.push(scene.add(&shade)?);
            self.scenes.push(behind);
        }
        let sections = if layout == UprightLayout::Camera {
            2
        } else {
            1
        };
        for _ in 0..sections {
            self.items.push(scene.add(source)?);
        }
        self.canvas.set_channel(0, Some(&scene));
        self.scenes.push(scene);
        self.laid = Some(layout);
        Ok(())
    }

    /// Whether `source` has a size it isn't placed for yet.
    fn is_late(&self, source: &Source) -> bool {
        let size = source.size();
        size != self.size && size.0 > 0 && size.1 > 0
    }

    /// Shows the clip's sections. For another source, `clear` it first.
    fn show(
        &mut self,
        ctx: &Context,
        source: &Source,
        look: &UprightLook,
    ) -> Result<(), onyxcast_obs::Error> {
        if self.laid != Some(look.layout) {
            self.lay(ctx, source, look.layout)?;
        }
        // libobs learns a video's size as it draws it, and doesn't draw an
        // item that is cut or made smooth before that. So these come later.
        // At its end a video has no size again.
        if self.is_late(source) {
            self.size = source.size();
        }
        if self.size == (0, 0) {
            return Ok(());
        }
        for (item, part) in self.items.iter().zip(look.parts(self.size)) {
            item.set_look(SMOOTH);
            item.set_transform(&stretched(&part));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Opens,
    /// On the way to where the part begins.
    Nears,
    Writes,
    /// All of it is played; the file is being finished.
    Ends,
    /// It is given up; the file still has to let go.
    Leaves,
}

/// What writes the file. Its fields go in this order.
struct Writer {
    output: Output,
    _video: Encoder,
    _audio: Encoder,
}

/// An upright video on its way into a file. Its fields go in this order.
pub(super) struct Export {
    writer: Option<Writer>,
    sound: ClipSound,
    picture: UprightPicture,
    source: Source,
    look: UprightLook,
    from: u64,
    to: u64,
    /// The file while it is written, and its name then.
    file: PathBuf,
    target: PathBuf,
    stage: Stage,
    since: Instant,
    told: f32,
    /// How it ended, once it leaves.
    end: UprightExport,
}

/// Where the file is until it is done: in the same folder, or it couldn't
/// just be renamed.
fn unfinished(target: &Path) -> PathBuf {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    free_path(
        target.with_file_name(format!("{UNFINISHED}{name}")),
        Path::exists,
    )
}

fn number(ms: i64) -> u64 {
    u64::try_from(ms).unwrap_or_default()
}

fn signed(ms: u64) -> i64 {
    i64::try_from(ms).unwrap_or(i64::MAX)
}

impl Export {
    fn enter(&mut self, stage: Stage, now: Instant) {
        self.stage = stage;
        self.since = now;
    }

    /// Stops at once; nothing is kept.
    fn leave(&mut self, end: UprightExport, now: Instant) {
        if self.stage == Stage::Leaves {
            return;
        }
        if let Some(writer) = &mut self.writer {
            writer.output.force_stop_in_background();
        }
        self.source.media_command(MediaCommand::Pause);
        self.end = end;
        self.enter(Stage::Leaves, now);
    }

    fn fail(&mut self, why: String, now: Instant) {
        log::warn!("no upright video: {why}");
        self.leave(UprightExport::Failed(why), now);
    }

    /// The output let go of the file.
    fn is_free(&self) -> bool {
        self.writer.as_ref().is_none_or(|writer| {
            !writer.output.is_stopping_in_background()
                && (writer.output.try_stopped().is_some() || !writer.output.is_active())
        })
    }
}

impl Engine<'_> {
    pub(super) fn exports_upright(&self) -> bool {
        self.highlights.export.is_some()
    }

    pub(super) fn export_upright(
        &mut self,
        file: PathBuf,
        target: PathBuf,
        (from, to): (u64, u64),
        look: UprightLook,
    ) {
        if self.exports_upright() {
            self.notice(tr!("Another upright video is still being saved"));
            return;
        }
        let begin = || -> Result<Export, String> {
            let words = |err: onyxcast_obs::Error| err.to_string();
            let source = tape(&self.ctx, "clip to export", &file)?;
            // Its last picture stays until the file has it.
            source.update(&Data::new().set_bool("clear_on_media_end", false));
            source.show_at_once();
            let mut picture = UprightPicture::new(&self.ctx, "Onyxcast export").map_err(words)?;
            (picture.show(&self.ctx, &source, &look)).map_err(words)?;
            Ok(Export {
                writer: None,
                sound: self.ctx.listen_to_clip(&source).map_err(words)?,
                picture,
                source,
                look,
                from,
                to,
                file: unfinished(&target),
                target,
                stage: Stage::Opens,
                since: Instant::now(),
                told: 0.0,
                end: UprightExport::Cancelled,
            })
        };
        match begin() {
            Ok(export) => {
                log::info!("an upright video of {} ms begins", to.saturating_sub(from));
                self.highlights.export = Some(export);
                self.emit(Event::Upright(UprightExport::Runs(0.0)));
            }
            Err(err) => {
                log::warn!("no upright video: {err}");
                self.emit(Event::Upright(UprightExport::Failed(err)));
            }
        }
    }

    pub(super) fn cancel_upright(&mut self) {
        if let Some(export) = &mut self.highlights.export {
            export.leave(UprightExport::Cancelled, Instant::now());
        }
    }

    /// What writes the picture and the sound. A graphics card that has no
    /// encoder left, or refuses, is not the end of it.
    fn upright_writer(&self, export: &Export) -> Result<Writer, String> {
        let quality = i64::from(self.profile.recording.quality).min(QUALITY);
        let start = |id: &str| -> Result<Writer, onyxcast_obs::Error> {
            let settings = if id == platform::H264 {
                platform::h264_file(quality)
            } else {
                Data::new()
                    .set_string("rate_control", "CRF")
                    .set_int("crf", quality)
                    .set_string("preset", "veryfast")
            };
            let video = (self.ctx).create_canvas_encoder(
                export.picture.canvas(),
                id,
                "Upright video",
                &settings,
            )?;
            let audio = (export.sound).create_encoder(&self.ctx, "Upright sound", SOUND_KBPS)?;
            let settings = Data::new().set_string("path", &slashed(&export.file));
            let output = (self.ctx).create_output("mp4_output", "Upright video", &settings)?;
            output.set_video_encoder(&video);
            output.set_audio_encoder(&audio, 0);
            output.start()?;
            Ok(Writer {
                output,
                _video: video,
                _audio: audio,
            })
        };
        let id = self.encoder_id_for(Picture::Vertical);
        match start(id) {
            Err(err) if id != X264 => {
                log::warn!("{id} doesn't write the upright video: {err}");
                start(X264)
            }
            done => done,
        }
        .map_err(|err| err.to_string())
    }

    /// Looks after the file that is written.
    pub(super) fn run_export(&mut self, now: Instant) {
        let Some(mut export) = self.highlights.export.take() else {
            return;
        };
        if self.step_export(&mut export, now) {
            self.highlights.export = Some(export);
            return;
        }
        let end = export.end.clone();
        let file = std::mem::take(&mut export.file);
        // Lets go of the file, and of the canvas.
        drop(export);
        if !matches!(end, UprightExport::Saved(_)) {
            let _ = std::fs::remove_file(file);
        }
        self.emit(Event::Upright(end));
        // New video settings had to wait.
        self.apply_video();
    }

    /// Whether it goes on.
    fn step_export(&mut self, export: &mut Export, now: Instant) -> bool {
        let state = export.source.media_state();
        let (length, at) = export.source.media_time();
        let (length, at) = (number(length), number(at));
        let waited = now - export.since;
        if export.picture.is_late(&export.source)
            && let Err(err) = (export.picture).show(&self.ctx, &export.source, &export.look)
        {
            export.fail(err.to_string(), now);
        }
        match export.stage {
            Stage::Opens => {
                if state == Some(MediaState::Playing) && length > 0 {
                    export.to = export.to.min(length);
                    export.from = export.from.min(export.to);
                    let jumps = export.from > BEFORE;
                    if jumps {
                        (export.source).set_media_time(signed(export.from - BEFORE));
                    }
                    export.enter(Stage::Nears, if jumps { now } else { now - JUMPS });
                } else if waited > OPENS {
                    export.fail(tr!("The clip can't be played").into(), now);
                }
            }
            Stage::Nears => {
                if waited < JUMPS || export.picture.size.0 == 0 {
                    // Not there yet.
                } else if state == Some(MediaState::Ended) || waited > NEARS {
                    export.fail(tr!("The clip can't be played").into(), now);
                } else if at >= export.from {
                    // It waits until the encoders are ready.
                    export.source.media_command(MediaCommand::Pause);
                    if at - export.from > TOO_FAR {
                        export.source.set_media_time(signed(export.from));
                    }
                    match self.upright_writer(export) {
                        Ok(writer) => {
                            export.writer = Some(writer);
                            export.source.media_command(MediaCommand::Play);
                            export.enter(Stage::Writes, Instant::now());
                        }
                        Err(err) => export.fail(err, now),
                    }
                }
            }
            Stage::Writes => {
                let stopped = export.writer.as_ref().and_then(|w| w.output.try_stopped());
                let all = export.to.saturating_sub(export.from).max(1);
                let most = Duration::from_millis(all * 2) + OPENS;
                if let Some(stop) = stopped {
                    export.fail(stop_reason(stop.code, stop.last_error.as_deref()), now);
                } else if state == Some(MediaState::Ended) || at >= export.to {
                    if let Some(writer) = &export.writer {
                        writer.output.stop();
                    }
                    export.enter(Stage::Ends, now);
                } else if waited > most {
                    export.fail(tr!("The clip can't be played").into(), now);
                } else {
                    let done = at.saturating_sub(export.from) as f32 / all as f32;
                    if done - export.told >= 0.01 {
                        export.told = done;
                        self.emit(Event::Upright(UprightExport::Runs(done.min(1.0))));
                    }
                }
            }
            Stage::Ends => {
                let stopped = export.writer.as_ref().and_then(|w| w.output.try_stopped());
                match stopped {
                    Some(stop) if stop.is_success() => {
                        // It is closed only with its output.
                        export.writer = None;
                        let target = free_path(std::mem::take(&mut export.target), Path::exists);
                        export.end = match std::fs::rename(&export.file, &target) {
                            Ok(()) => {
                                log::info!("an upright video is saved");
                                UprightExport::Saved(target)
                            }
                            Err(err) => UprightExport::Failed(err.to_string()),
                        };
                        return false;
                    }
                    Some(stop) => {
                        export.fail(stop_reason(stop.code, stop.last_error.as_deref()), now);
                    }
                    None if waited > FINISH => {
                        export.fail(tr!("The file could not be finished").into(), now);
                    }
                    None => {}
                }
            }
            Stage::Leaves => return !(export.is_free() || waited > FINISH),
        }
        true
    }

    /// Gives up what is being written, before libobs goes.
    pub(super) fn shut_down_upright(&mut self) {
        self.show_upright(None);
        let Some(mut export) = self.highlights.export.take() else {
            return;
        };
        let file = std::mem::take(&mut export.file);
        if let Some(writer) = &export.writer {
            writer.output.force_stop();
            writer.output.wait_stopped(FINISH);
        }
        drop(export);
        let _ = std::fs::remove_file(file);
    }

    // --- In the Trim window --------------------------------------------------------

    /// How the Trim window's clip is shown upright, or that it isn't.
    pub(super) fn show_upright(&mut self, look: Option<UprightLook>) {
        let was = self.highlights.upright.is_some();
        match look {
            Some(look) => {
                self.highlights.look_upright = look;
                if !was {
                    match UprightPicture::new(&self.ctx, "Onyxcast upright") {
                        Ok(picture) => self.highlights.upright = Some(picture),
                        Err(err) => self.notice(tr!("Preview unavailable: {0}", err)),
                    }
                    self.view_clip();
                } else {
                    self.place_upright();
                }
            }
            None if was => {
                // The view lets go of the canvas first.
                if let Some(view) = &self.highlights.view {
                    view.set_canvas(None);
                }
                self.highlights.upright = None;
                self.view_clip();
            }
            None => {}
        }
    }

    /// The Trim window's clip has another source, view or way to be shown.
    pub(super) fn view_clip(&mut self) {
        let source = self.highlights.trim.as_ref().map(|trim| &trim.source);
        let Some(picture) = &mut self.highlights.upright else {
            if let Some(view) = &self.highlights.view {
                view.set_source(source.map(|s| s as &dyn AsSource));
            }
            return;
        };
        if let Some(view) = &self.highlights.view {
            view.set_source(None);
            view.set_canvas(Some(picture.canvas()));
        }
        picture.clear();
        self.place_upright();
    }

    /// The Trim window's clip has drawn its first picture.
    pub(super) fn settle_upright(&mut self) {
        let highlights = &self.highlights;
        if let (Some(picture), Some(trim)) = (&highlights.upright, &highlights.trim)
            && picture.is_late(&trim.source)
        {
            self.place_upright();
        }
    }

    /// Moves the sections to where the user has them.
    pub(super) fn place_upright(&mut self) {
        let highlights = &mut self.highlights;
        if let (Some(picture), Some(trim)) = (&mut highlights.upright, &highlights.trim)
            && let Err(err) = picture.show(&self.ctx, &trim.source, &highlights.look_upright)
        {
            log::warn!("cannot show a clip upright: {err}");
        }
    }
}
