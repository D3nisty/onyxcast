//! The core thread: owns libobs and the app state, handles commands one at a
//! time and reports every change as an event.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use onyxcast_obs::{
    AudioSettings, Context, Data, Display, Encoder, NativeWindow, Output, RuntimePaths, Scene,
    SceneItem, Source, StartupOptions, VideoSettings, outstanding_allocations,
};

use crate::{
    CoreConfig, Event, ItemId, Message, RecordingState, SceneId, SceneInfo, SourceInfo, SourceKind,
};

const NVENC: &str = "obs_nvenc_h264_tex";
const X264: &str = "obs_x264";

/// The preview's background around the letterboxed canvas until the UI sends
/// the theme's `preview.background`.
const DEFAULT_PREVIEW_BACKGROUND: [u8; 3] = [0x16, 0x18, 0x1D];

/// How often a running recording is checked for failures. The core thread
/// only wakes up on a timer while recording; otherwise it sleeps until the
/// next command.
const RECORDING_POLL: Duration = Duration::from_millis(250);

/// How long shutting down waits for a recording to finish its file.
const STOP_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) fn run(config: &CoreConfig, rx: &Receiver<Message>, events: &dyn Fn(Event)) {
    let started = Instant::now();
    let mut engine = match Engine::start(config, events) {
        Ok(engine) => engine,
        Err(err) => {
            log::error!("libobs failed to start: {err}");
            events(Event::Failed(err));
            // Keep the channel open until the UI shuts down.
            while let Ok(msg) = rx.recv() {
                if matches!(msg, Message::Shutdown) {
                    break;
                }
            }
            return;
        }
    };
    log::info!("core ready in {} ms", started.elapsed().as_millis());

    loop {
        let msg = if engine.recording.is_some() {
            match rx.recv_timeout(RECORDING_POLL) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(msg) => Some(msg),
                Err(_) => break,
            }
        };
        engine.poll_recording();
        match msg {
            Some(Message::Command(command)) => {
                log::debug!("command: {command:?}");
                engine.handle(command);
            }
            Some(Message::Shutdown) => break,
            None => {}
        }
    }
    engine.shutdown();
}

struct SceneEntry {
    id: SceneId,
    name: String,
    scene: Scene,
    /// Bottom-most first, as libobs orders them.
    items: Vec<ItemEntry>,
}

struct ItemEntry {
    id: ItemId,
    name: String,
    kind: SourceKind,
    visible: bool,
    item: SceneItem,
    _source: Source,
}

struct Recording {
    output: Output,
    path: PathBuf,
    stopping: bool,
    // The output holds its own references; these keep ours until it's done.
    _video: Encoder,
    _audio: Encoder,
}

/// Field order is drop order: every engine object goes before `ctx`.
struct Engine<'a> {
    events: &'a dyn Fn(Event),
    recordings_dir: PathBuf,
    video: VideoSettings,
    encoder_id: &'static str,
    preview: Option<Display>,
    preview_enabled: bool,
    preview_background: [u8; 3],
    recording: Option<Recording>,
    scenes: Vec<SceneEntry>,
    current: Option<SceneId>,
    next_id: u64,
    desktop_audio: Option<Source>,
    ctx: Context,
}

impl<'a> Engine<'a> {
    fn start(config: &CoreConfig, events: &'a dyn Fn(Event)) -> Result<Self, String> {
        let runtime = RuntimePaths::detect();
        if !runtime.is_complete() {
            return Err(format!(
                "libobs runtime not found at {} (run `cargo xtask fetch-obs`)",
                runtime.bin_dir.display()
            ));
        }
        // libobs changes the working directory; resolve our paths first.
        let recordings_dir = std::path::absolute(&config.recordings_dir)
            .unwrap_or_else(|_| config.recordings_dir.clone());

        let ctx = Context::startup(StartupOptions {
            module_config_dir: config.plugin_config_dir.clone(),
            ..StartupOptions::new(runtime.clone())
        })
        .map_err(|e| e.to_string())?;
        let video = VideoSettings::default();
        ctx.reset_audio(&AudioSettings::default())
            .map_err(|e| e.to_string())?;
        ctx.reset_video(&video).map_err(|e| e.to_string())?;

        let report = ctx.load_modules(&runtime);
        log::info!(
            "plugins: {} loaded, {} skipped (need the OBS frontend), {} failed",
            report.loaded.len(),
            report.skipped.len(),
            report.failed.len()
        );
        for (name, why) in &report.failed {
            log::info!("plugin {name} failed: {why}");
        }

        let encoder_id = if ctx.encoder_types().iter().any(|id| id == NVENC) {
            NVENC
        } else {
            log::warn!("NVENC not available, recordings use x264");
            X264
        };

        let desktop_audio = match ctx.create_source(
            "wasapi_output_capture",
            "Desktop Audio",
            &Data::new().set_string("device_id", "default"),
        ) {
            Ok(source) => {
                ctx.set_output_source(1, Some(&source));
                Some(source)
            }
            Err(err) => {
                log::warn!("no desktop audio: {err}");
                None
            }
        };

        let mut engine = Self {
            events,
            recordings_dir,
            video,
            encoder_id,
            preview: None,
            preview_enabled: true,
            preview_background: DEFAULT_PREVIEW_BACKGROUND,
            recording: None,
            scenes: Vec::new(),
            current: None,
            next_id: 1,
            desktop_audio,
            ctx,
        };
        engine.emit(Event::Ready {
            encoder: encoder_label(encoder_id).into(),
        });
        engine.add_scene();
        engine.add_source(SourceKind::Display);
        engine.emit(Event::Recording(RecordingState::Idle));
        Ok(engine)
    }

    fn emit(&self, event: Event) {
        (self.events)(event);
    }

    fn notice(&self, text: impl Into<String>) {
        let text = text.into();
        log::info!("notice: {text}");
        self.emit(Event::Notice(text));
    }

    fn handle(&mut self, command: crate::Command) {
        use crate::Command as C;
        match command {
            C::AttachPreview {
                window,
                width,
                height,
            } => self.attach_preview(window, width, height),
            C::ResizePreview { width, height } => {
                if let Some(preview) = &self.preview {
                    preview.resize(width, height);
                }
            }
            C::SetPreviewEnabled(enabled) => {
                self.preview_enabled = enabled;
                if let Some(preview) = &self.preview {
                    preview.set_enabled(enabled);
                }
            }
            C::DetachPreview => self.preview = None,
            C::SetPreviewBackground(rgb) => {
                self.preview_background = rgb;
                if let Some(preview) = &self.preview {
                    preview.set_background(rgb);
                }
            }
            C::AddScene => self.add_scene(),
            C::RemoveScene(id) => self.remove_scene(id),
            C::SelectScene(id) => self.select_scene(id),
            C::AddSource(kind) => self.add_source(kind),
            C::RemoveSource(id) => self.remove_source(id),
            C::SetSourceVisible(id, visible) => self.set_source_visible(id, visible),
            C::StartRecording => self.start_recording(),
            C::StopRecording => self.stop_recording(),
        }
    }

    // --- Preview ------------------------------------------------------------

    fn attach_preview(&mut self, window: NativeWindow, width: u32, height: u32) {
        self.preview = None;
        match self
            .ctx
            .create_display(window, width, height, self.preview_background)
        {
            Ok(display) => {
                display.set_enabled(self.preview_enabled);
                self.preview = Some(display);
            }
            Err(err) => self.notice(format!("Preview unavailable: {err}")),
        }
    }

    // --- Scenes -------------------------------------------------------------

    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn current_scene(&self) -> Option<&SceneEntry> {
        self.scenes.iter().find(|s| Some(s.id) == self.current)
    }

    fn current_scene_mut(&mut self) -> Option<&mut SceneEntry> {
        let current = self.current;
        self.scenes.iter_mut().find(|s| Some(s.id) == current)
    }

    fn add_scene(&mut self) {
        let name = unique_name("Scene", self.scenes.iter().map(|s| s.name.as_str()));
        match self.ctx.create_scene(&name) {
            Ok(scene) => {
                let id = self.next_id();
                self.scenes.push(SceneEntry {
                    id,
                    name,
                    scene,
                    items: Vec::new(),
                });
                self.select_scene(id);
            }
            Err(err) => self.notice(format!("Could not add a scene: {err}")),
        }
    }

    fn remove_scene(&mut self, id: SceneId) {
        if self.scenes.len() <= 1 {
            self.notice("The last scene can't be removed");
            return;
        }
        let Some(index) = self.scenes.iter().position(|s| s.id == id) else {
            return;
        };
        let was_current = self.current == Some(id);
        // Dropping the entry removes the scene from libobs.
        self.scenes.remove(index);
        if was_current {
            let next = self.scenes[index.min(self.scenes.len() - 1)].id;
            self.select_scene(next);
        } else {
            self.publish_scenes();
        }
    }

    fn select_scene(&mut self, id: SceneId) {
        let Some(entry) = self.scenes.iter().find(|s| s.id == id) else {
            return;
        };
        self.ctx.set_output_source(0, Some(&entry.scene));
        self.current = Some(id);
        self.publish_scenes();
        self.publish_sources();
    }

    fn publish_scenes(&self) {
        self.emit(Event::Scenes {
            scenes: self
                .scenes
                .iter()
                .map(|s| SceneInfo {
                    id: s.id,
                    name: s.name.clone(),
                })
                .collect(),
            current: self.current,
        });
    }

    // --- Sources ------------------------------------------------------------

    fn add_source(&mut self, kind: SourceKind) {
        if self.current.is_none() {
            return;
        }
        // libobs source names are global, so make them unique across scenes.
        let name = unique_name(
            kind.label(),
            self.scenes
                .iter()
                .flat_map(|s| s.items.iter().map(|i| i.name.as_str())),
        );
        let canvas = (self.video.base_width, self.video.base_height);
        let source = match kind.create(&self.ctx, &name, canvas) {
            Ok(source) => source,
            Err(err) => {
                self.notice(format!("Could not add {}: {err}", kind.label()));
                return;
            }
        };
        let id = self.next_id();
        let Some(scene) = self.current_scene_mut() else {
            return;
        };
        let item = match scene.scene.add(&source) {
            Ok(item) => item,
            Err(err) => {
                self.notice(format!("Could not add {name}: {err}"));
                return;
            }
        };
        if kind.fills_canvas() {
            item.fit_to(canvas.0, canvas.1);
        }
        scene.items.push(ItemEntry {
            id,
            name,
            kind,
            visible: item.is_visible(),
            item,
            _source: source,
        });
        self.publish_sources();
    }

    fn remove_source(&mut self, id: ItemId) {
        let Some(scene) = self.current_scene_mut() else {
            return;
        };
        let Some(index) = scene.items.iter().position(|i| i.id == id) else {
            return;
        };
        let entry = scene.items.remove(index);
        entry.item.remove();
        drop(entry);
        self.publish_sources();
    }

    fn set_source_visible(&mut self, id: ItemId, visible: bool) {
        let Some(scene) = self.current_scene_mut() else {
            return;
        };
        let Some(entry) = scene.items.iter_mut().find(|i| i.id == id) else {
            return;
        };
        entry.item.set_visible(visible);
        entry.visible = visible;
        self.publish_sources();
    }

    fn publish_sources(&self) {
        let items = self
            .current_scene()
            .map(|scene| {
                scene
                    .items
                    .iter()
                    .rev()
                    .map(|i| SourceInfo {
                        id: i.id,
                        name: i.name.clone(),
                        kind: i.kind,
                        visible: i.visible,
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.emit(Event::Sources(items));
    }

    // --- Recording ----------------------------------------------------------

    fn start_recording(&mut self) {
        if self.recording.is_some() {
            return;
        }
        match self.create_recording() {
            Ok(recording) => {
                log::info!("recording to {}", recording.path.display());
                self.emit(Event::Recording(RecordingState::Recording {
                    path: recording.path.clone(),
                    since: Instant::now(),
                }));
                self.recording = Some(recording);
            }
            Err(err) => self.notice(format!("Recording failed to start: {err}")),
        }
    }

    fn create_recording(&self) -> Result<Recording, String> {
        let path = recording_path(&self.recordings_dir);
        let video_settings = if self.encoder_id == NVENC {
            Data::new()
                .set_string("rate_control", "CQP")
                .set_int("cqp", 20)
                .set_string("preset", "p5")
        } else {
            Data::new()
                .set_string("rate_control", "CRF")
                .set_int("crf", 20)
                .set_string("preset", "veryfast")
        };
        let err = |e: onyxcast_obs::Error| e.to_string();
        let video = self
            .ctx
            .create_video_encoder(self.encoder_id, "Recording Video", &video_settings)
            .map_err(err)?;
        let audio = self
            .ctx
            .create_audio_encoder(
                "ffmpeg_aac",
                "Recording Audio",
                &Data::new().set_int("bitrate", 192),
                0,
            )
            .map_err(err)?;
        let output = self
            .ctx
            .create_output(
                "ffmpeg_muxer",
                "Recording",
                &Data::new().set_string("path", &path.to_string_lossy().replace('\\', "/")),
            )
            .map_err(err)?;
        output.set_video_encoder(&video);
        output.set_audio_encoder(&audio, 0);
        output.start().map_err(err)?;
        Ok(Recording {
            output,
            path,
            stopping: false,
            _video: video,
            _audio: audio,
        })
    }

    fn stop_recording(&mut self) {
        let Some(recording) = &mut self.recording else {
            return;
        };
        if !recording.stopping {
            recording.stopping = true;
            recording.output.stop();
            self.emit(Event::Recording(RecordingState::Stopping));
        }
    }

    /// Notices a recording that stopped, on request or because it failed.
    fn poll_recording(&mut self) {
        let Some(stop) = self.recording.as_ref().and_then(|r| r.output.try_stopped()) else {
            return;
        };
        let Some(recording) = self.recording.take() else {
            return;
        };
        if stop.is_success() {
            self.notice(format!("Recording saved to {}", recording.path.display()));
        } else {
            self.notice(format!(
                "Recording stopped with an error (code {}): {}",
                stop.code,
                stop.last_error.unwrap_or_default()
            ));
        }
        drop(recording);
        self.emit(Event::Recording(RecordingState::Idle));
    }

    // --- Shutdown -----------------------------------------------------------

    fn shutdown(mut self) {
        if let Some(recording) = self.recording.take() {
            log::info!("finishing the recording before shutting down");
            if !recording.stopping {
                recording.output.stop();
            }
            match recording.output.wait_stopped(STOP_TIMEOUT) {
                Some(stop) if stop.is_success() => {
                    log::info!("recording saved to {}", recording.path.display());
                }
                Some(stop) => log::warn!("recording ended with code {}", stop.code),
                None => log::warn!("recording did not stop within {STOP_TIMEOUT:?}"),
            }
        }
        self.preview = None;
        self.scenes.clear();
        self.desktop_audio = None;
        drop(self);
        log::info!(
            "libobs shut down with {} outstanding allocations",
            outstanding_allocations()
        );
    }
}

fn encoder_label(id: &str) -> &'static str {
    match id {
        NVENC => "NVENC H.264",
        X264 => "x264",
        _ => "unknown encoder",
    }
}

/// `base`, or `base 2`, `base 3`, … if that name is taken.
fn unique_name<'n>(base: &str, taken: impl Iterator<Item = &'n str> + Clone) -> String {
    if !taken.clone().any(|n| n == base) {
        return base.to_owned();
    }
    (2..)
        .map(|i| format!("{base} {i}"))
        .find(|candidate| !taken.clone().any(|n| n == candidate))
        .expect("an unused name")
}

fn recording_path(dir: &Path) -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    dir.join(format!("onyxcast-{secs}.mkv"))
}

#[cfg(test)]
mod tests {
    use super::unique_name;

    #[test]
    fn unique_names() {
        let none: [&str; 0] = [];
        assert_eq!(unique_name("Scene", none.iter().copied()), "Scene");
        let taken = ["Scene", "Scene 2", "Text"];
        assert_eq!(unique_name("Scene", taken.iter().copied()), "Scene 3");
        assert_eq!(unique_name("Color", taken.iter().copied()), "Color");
    }
}
