//! Pausing and splitting the recording, and naming its files as OBS does.
//!
//! Every recording is an output ([`RecordingFormat::output`]) started with
//! `split_file`, so a manual split always works; the profile's split time or size makes
//! libobs split by itself. libobs names each new file from `directory`,
//! `format` and `extension` and reports it with the "file_changed" signal.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use onyxcast_obs::{Canvas, Data, Encoder, Output, formatted_file_name};

use super::{Engine, Recording, isolated};
#[cfg(doc)]
use crate::profile::RecordingFormat;
use crate::profile::RecordingSettings;
use crate::{Event, Picture, RecordingState};

/// OBS's file names: `2026-12-19 14-03-27.mkv`.
const FILE_NAME_FORMAT: &str = "%CCYY-%MM-%DD %hh-%mm-%ss";

/// What the vertical picture's files have in their names after the others'.
const VERTICAL: &str = "Vertical";

/// How long the end of a recording waits for the vertical file.
const FINISH: Duration = Duration::from_secs(5);

/// A few frames, whatever the frame rate.
const PAUSE_AT_LEAST: Duration = Duration::from_millis(200);

/// The first file of a recording started now in `dir`.
pub(super) fn first_path(dir: &Path, extension: &str) -> PathBuf {
    let mut name = formatted_file_name(FILE_NAME_FORMAT, extension, true);
    if name.is_empty() {
        name = format!("Recording.{extension}");
    }
    free_path(dir.join(name), Path::exists)
}

/// `path` if it is free, else the first free `name (2).ext`, `name (3).ext`
/// and so on, as libobs picks the names of split files.
pub(crate) fn free_path(path: PathBuf, exists: impl Fn(&Path) -> bool) -> PathBuf {
    if !exists(&path) {
        return path;
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let extension = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (2..)
        .map(|n| path.with_file_name(format!("{stem} ({n}){extension}")))
        .find(|p| !exists(p))
        .unwrap_or(path)
}

/// libobs wants forward slashes in paths.
pub(super) fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The recording output's settings: the first file, where and how to name
/// the next ones, and when to split.
pub(super) fn output_settings(path: &Path, dir: &Path, recording: &RecordingSettings) -> Data {
    let (max_time_sec, max_size_mb) = recording.split_limits();
    Data::new()
        .set_string("path", &slashed(path))
        .set_string("directory", &slashed(dir))
        .set_string("format", FILE_NAME_FORMAT)
        .set_string("extension", recording.format.extension())
        .set_bool("allow_spaces", true)
        .set_bool("split_file", true)
        .set_int("max_time_sec", max_time_sec)
        .set_int("max_size_mb", max_size_mb)
}

/// The vertical picture's own file, written next to the recording: it is
/// paused, split and stopped with it and shares its audio encoders.
pub(super) struct VerticalFile {
    output: Output,
    /// The file being written; a split starts the next one.
    path: PathBuf,
    /// It ended before the recording did.
    ended: bool,
    // Kept until the output is done. The canvas goes after its encoder.
    _video: Encoder,
    _canvas: Option<Canvas>,
}

impl VerticalFile {
    pub(super) fn stop(&self) {
        if !self.ended {
            self.output.stop();
        }
    }

    /// Waits a little for the file to be finished, after the recording is.
    /// Returns it, unless something went wrong.
    pub(super) fn finish(&mut self) -> Option<PathBuf> {
        if self.ended {
            return None;
        }
        self.ended = true;
        let stopped = self.output.try_stopped().or_else(|| {
            // The recording may have ended by itself.
            self.output.stop();
            self.output.wait_stopped(FINISH)
        });
        self.follow_files();
        match stopped {
            Some(stop) if stop.is_success() => Some(self.path.clone()),
            Some(stop) => {
                log::warn!("the vertical recording ended with code {}", stop.code);
                None
            }
            None => {
                log::warn!("the vertical recording did not finish in time");
                None
            }
        }
    }

    fn follow_files(&mut self) {
        while let Some(next) = self.output.next_file() {
            self.path = PathBuf::from(next.replace('/', "\\"));
        }
    }
}

impl Recording {
    pub(super) fn has_vertical(&self) -> bool {
        self.vertical.is_some()
    }

    pub(super) fn has_own_picture(&self) -> bool {
        self.canvas.is_some()
    }
}

impl Engine<'_> {
    /// Starts the vertical picture's file for the recording `main` in
    /// `dir`, if the profile wants one. Without it the recording goes on.
    pub(super) fn start_vertical_file(
        &self,
        main: &Path,
        dir: &Path,
        audio: &[Encoder],
    ) -> Option<VerticalFile> {
        if !self.profile.vertical.record {
            return None;
        }
        let canvas = self.vertical.as_ref()?.canvas();
        let start = || -> Result<VerticalFile, onyxcast_obs::Error> {
            let path = isolated::path_for(main, VERTICAL, Path::exists);
            let (id, settings) = self.file_video_settings(Picture::Vertical, false);
            let video =
                (self.ctx).create_canvas_encoder(canvas, id, "Recording Vertical", &settings)?;
            let settings = output_settings(&path, dir, &self.profile.recording)
                .set_string("format", &format!("{FILE_NAME_FORMAT} - {VERTICAL}"));
            let kind = self.profile.recording.format.output();
            let mut output = (self.ctx).create_output(kind, "Recording Vertical", &settings)?;
            output.set_video_encoder(&video);
            for (index, encoder) in audio.iter().enumerate() {
                output.set_audio_encoder(encoder, index);
            }
            output.watch_files();
            output.start()?;
            log::info!("recording the vertical picture to {}", path.display());
            Ok(VerticalFile {
                output,
                path,
                ended: false,
                _video: video,
                _canvas: canvas.new_ref(),
            })
        };
        start()
            .map_err(|err| self.notice(tr!("The vertical picture is not recorded: {0}", err)))
            .ok()
    }

    /// Notices a vertical file that ended early, and its splits.
    fn poll_vertical_file(&mut self) {
        let Some(recording) = &mut self.recording else {
            return;
        };
        let stopping = recording.stop_requested.is_some();
        let Some(vertical) = recording.vertical.as_mut().filter(|v| !v.ended) else {
            return;
        };
        vertical.follow_files();
        if stopping {
            return;
        }
        if let Some(stop) = vertical.output.try_stopped() {
            vertical.ended = true;
            let why = super::stop_reason(stop.code, stop.last_error.as_deref());
            self.notice(tr!("The vertical picture is no longer recorded: {0}", why));
        }
    }

    /// Tells the UI the recording's file, time and whether it is paused.
    pub(super) fn emit_recording_state(&self) {
        let Some(recording) = &self.recording else {
            return;
        };
        let path = recording.path.clone();
        let state = match recording.paused_at {
            Some(at) => RecordingState::Paused {
                path,
                elapsed: at.duration_since(recording.since),
            },
            None => RecordingState::Recording {
                path,
                since: recording.since,
                can_pause: recording.output.can_pause(),
                // Every recording is started with `split_file`.
                can_split: true,
            },
        };
        self.emit(Event::Recording(state));
    }

    pub(super) fn set_recording_paused(&mut self, paused: bool) {
        let Some(recording) = &mut self.recording else {
            return;
        };
        if recording.stop_requested.is_some() || recording.paused_at.is_some() == paused {
            return;
        }
        if !recording.output.can_pause() {
            self.notice(tr!("This recording can't be paused"));
            return;
        }
        // libobs pauses at the next frame. Resumed before that (a remote
        // client's batch can), it would stay paused and never stop.
        if let Some(at) = recording.paused_at {
            std::thread::sleep(PAUSE_AT_LEAST.saturating_sub(at.elapsed()));
        }
        if !recording.output.set_paused(paused) {
            self.notice(if paused {
                tr!("The recording could not be paused; try again in a moment")
            } else {
                tr!("The recording could not be resumed; try again in a moment")
            });
            return;
        }
        for iso in &recording.isolated {
            iso.set_paused(paused);
        }
        if let Some(vertical) = recording.vertical.as_ref().filter(|v| !v.ended) {
            vertical.output.set_paused(paused);
        }
        let now = Instant::now();
        if paused {
            recording.paused_at = Some(now);
        } else if let Some(at) = recording.paused_at.take() {
            recording.since += now.duration_since(at);
        }
        log::info!("recording {}", if paused { "paused" } else { "resumed" });
        self.pause_subtitles(paused);
        self.emit_recording_state();
    }

    pub(super) fn split_recording(&mut self) {
        let Some(recording) = &self.recording else {
            self.notice(tr!("Start recording first"));
            return;
        };
        if recording.stop_requested.is_some() {
            return;
        }
        // libobs cuts at the next keyframe, and none comes while paused.
        if recording.paused_at.is_some() {
            self.notice(tr!("Resume the recording first, then split"));
            return;
        }
        if recording.output.split_file() {
            log::info!("splitting the recording at the next keyframe");
            if let Some(vertical) = recording.vertical.as_ref().filter(|v| !v.ended) {
                vertical.output.split_file();
            }
        } else {
            self.notice(tr!("This recording can't be split"));
        }
    }

    /// Follows the files a split started: the one before is finished.
    pub(super) fn poll_recording_files(&mut self) {
        self.poll_vertical_file();
        let Some(recording) = &mut self.recording else {
            return;
        };
        let mut finished = Vec::new();
        let mut begun = Vec::new();
        while let Some((next, frames)) = recording.output.next_file_at() {
            let next = PathBuf::from(next.replace('/', "\\"));
            begun.push((next.clone(), frames));
            finished.push(std::mem::replace(&mut recording.path, next));
        }
        if finished.is_empty() {
            return;
        }
        for (path, frames) in begun {
            self.split_subtitles(&path, frames);
        }
        for path in finished {
            self.notice(tr!("Recording part saved to {0}", path.display()));
        }
        self.emit_recording_state();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::SplitMode;

    #[test]
    fn free_names_count_up_like_libobs() {
        let taken = [
            PathBuf::from(r"C:\rec\2026-12-19 14-03-27.mkv"),
            PathBuf::from(r"C:\rec\2026-12-19 14-03-27 (2).mkv"),
        ];
        let exists = |p: &Path| taken.iter().any(|t| t == p);
        assert_eq!(
            free_path(PathBuf::from(r"C:\rec\new.mkv"), exists),
            PathBuf::from(r"C:\rec\new.mkv")
        );
        assert_eq!(
            free_path(taken[0].clone(), exists),
            PathBuf::from(r"C:\rec\2026-12-19 14-03-27 (3).mkv")
        );
    }

    #[test]
    fn output_settings_split_as_the_profile_says() {
        let mut recording = RecordingSettings {
            split: SplitMode::Time,
            split_minutes: 10,
            ..RecordingSettings::default()
        };
        let path = Path::new(r"C:\rec\a.mkv");
        let json = output_settings(path, Path::new(r"C:\rec"), &recording).to_json();
        for part in [
            r#""path":"C:/rec/a.mkv""#,
            r#""directory":"C:/rec""#,
            r#""format":"%CCYY-%MM-%DD %hh-%mm-%ss""#,
            r#""extension":"mkv""#,
            r#""split_file":true"#,
            r#""max_time_sec":600"#,
            r#""max_size_mb":0"#,
        ] {
            assert!(
                json.replace(' ', "").contains(&part.replace(' ', "")),
                "{part} in {json}"
            );
        }
        recording.split = SplitMode::Off;
        let json = output_settings(path, Path::new(r"C:\rec"), &recording).to_json();
        assert!(
            json.replace(' ', "").contains(r#""max_time_sec":0"#),
            "{json}"
        );
    }
}
