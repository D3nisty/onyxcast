//! Recording sources separately ("ISO" recording): while recording, each
//! source marked "Record separately" (e.g. every camera) also goes to a
//! file of its own next to the program recording, named after it:
//! `2026-12-21 18-03-27 - Sony A7.mkv`. Each has its own view and video
//! encoder at the source's size and the program recording's audio.
//!
//! The mark is a private flag of the source, saved with the scene
//! collection. Files are not split with the program recording.

use std::path::{Path, PathBuf};
use std::time::Duration;

use onyxcast_i18n::tr;
use onyxcast_obs::{Encoder, SourceRecording};

use super::Engine;
use super::recording::{free_path, slashed};
use crate::{ItemId, Picture};

/// The source's private flag.
pub(super) const FLAG: &str = "onyxcast_record_separately";

/// How long the end of a recording waits for the separate files.
const FINISH: Duration = Duration::from_secs(5);

/// One source being recorded on its own.
pub(super) struct Isolated {
    /// The source's name.
    pub(super) name: String,
    pub(super) path: PathBuf,
    recording: SourceRecording,
    stopped: bool,
}

impl Isolated {
    pub(super) fn stop(&self) {
        if !self.stopped {
            self.recording.output().stop();
        }
    }

    pub(super) fn set_paused(&self, paused: bool) {
        if !self.stopped && self.recording.output().can_pause() {
            self.recording.output().set_paused(paused);
        }
    }
}

/// Characters Windows does not allow in file names.
fn file_safe(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let safe = safe.trim().trim_end_matches('.').to_owned();
    if safe.is_empty() {
        "Source".into()
    } else {
        safe
    }
}

/// The separate file for `source` next to the program recording `main`:
/// `<main's name> - <source>.<main's extension>`, free.
pub(super) fn path_for(main: &Path, source: &str, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let stem = main
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let extension = main
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let name = format!("{stem} - {}{extension}", file_safe(source));
    free_path(main.with_file_name(name), exists)
}

/// Waits a little for the separate files to finish after the program
/// recording stopped, so they close properly.
pub(super) fn finish(isolated: &[Isolated]) {
    for iso in isolated.iter().filter(|i| !i.stopped) {
        if iso.recording.output().try_stopped().is_none()
            && iso.recording.output().wait_stopped(FINISH).is_none()
        {
            log::warn!(
                "separate recording of `{}` did not finish in time",
                iso.name
            );
        } else {
            log::info!("separate recording saved to {}", iso.path.display());
        }
    }
}

impl Engine<'_> {
    /// Sources to record separately: in any scene, marked, with a picture;
    /// each once, by name.
    fn marked_sources(&self) -> Vec<onyxcast_obs::Source> {
        let mut names: Vec<String> = Vec::new();
        let mut sources = Vec::new();
        for item in self.scenes.iter().flat_map(|s| &s.items) {
            if names.contains(&item.name)
                || !item.source.has_video()
                || !item.source.private_flag(FLAG)
            {
                continue;
            }
            if let Some(source) = item.source.new_ref() {
                names.push(item.name.clone());
                sources.push(source);
            }
        }
        sources
    }

    /// Starts recording one source next to the program recording `main`.
    fn start_one(
        &self,
        source: &onyxcast_obs::Source,
        main: &Path,
        audio: &[Encoder],
    ) -> Result<Isolated, String> {
        let name = source.name();
        let path = path_for(main, &name, Path::exists);
        let (encoder_id, settings) = self.file_video_settings(Picture::Horizontal, false);
        let output_settings = onyxcast_obs::Data::new().set_string("path", &slashed(&path));
        // Also what the stream doesn't show, or stops showing meanwhile.
        let seen = self.ctx.revealed(source).map_err(|e| e.to_string())?;
        let recording = self
            .ctx
            .create_source_recording(
                &seen,
                &format!("Separate {name}"),
                encoder_id,
                &settings,
                self.profile.recording.format.output(),
                &output_settings,
                audio,
            )
            .map_err(|e| e.to_string())?;
        recording.output().start().map_err(|e| e.to_string())?;
        let (w, h) = recording.size();
        log::info!(
            "recording `{name}` separately at {w}x{h} to {}",
            path.display()
        );
        Ok(Isolated {
            name,
            path,
            recording,
            stopped: false,
        })
    }

    /// Starts the separate recordings for a program recording to `main`.
    pub(super) fn start_isolated(&self, main: &Path, audio: &[Encoder]) -> Vec<Isolated> {
        let mut started = Vec::new();
        for source in self.marked_sources() {
            match self.start_one(&source, main, audio) {
                Ok(iso) => started.push(iso),
                Err(err) => self.notice(tr!(
                    "Recording {0} separately failed: {1}",
                    source.name(),
                    err
                )),
            }
        }
        started
    }

    /// [`crate::Command::SetRecordSeparately`]: marks the source and, while
    /// recording, starts or stops its file at once.
    pub(super) fn set_record_separately(&mut self, id: ItemId, on: bool) {
        let Some(entry) = self.find_item(id) else {
            return;
        };
        if on && !entry.source.has_video() {
            return;
        }
        entry.source.set_private_flag(FLAG, on);
        let name = entry.name.clone();
        if let Some(source) = entry.source.new_ref() {
            self.follow_separate_mark(&name, &source, on);
        }
        self.publish_sources();
        self.save_collection();
    }

    /// While recording, starts or stops the file of the source `name`, whose
    /// mark changed.
    pub(super) fn follow_separate_mark(
        &mut self,
        name: &str,
        source: &onyxcast_obs::Source,
        on: bool,
    ) {
        if let Some(recording) = &self.recording
            && recording.stop_requested.is_none()
        {
            let running = recording
                .isolated
                .iter()
                .position(|i| i.name == name && !i.stopped);
            match (on, running) {
                (true, None) => {
                    let main = recording.path.clone();
                    match self.start_one(source, &main, &recording.audio) {
                        Ok(iso) => {
                            if let Some(recording) = &mut self.recording {
                                recording.isolated.push(iso);
                            }
                        }
                        Err(err) => {
                            self.notice(tr!("Recording {0} separately failed: {1}", name, err));
                        }
                    }
                }
                (false, Some(index)) => {
                    if let Some(recording) = &mut self.recording {
                        let iso = &mut recording.isolated[index];
                        iso.recording.output().stop();
                        iso.stopped = true;
                        log::info!("stopped recording `{}` separately", iso.name);
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separate_files_are_named_after_the_source() {
        let main = Path::new(r"C:\rec\2026-12-21 18-03-27.mkv");
        assert_eq!(
            path_for(main, "Sony A7", |_| false),
            Path::new(r"C:\rec\2026-12-21 18-03-27 - Sony A7.mkv")
        );
        assert_eq!(
            path_for(main, r#"Cam: "left"/1"#, |_| false),
            Path::new(r"C:\rec\2026-12-21 18-03-27 - Cam_ _left__1.mkv")
        );
        assert_eq!(
            path_for(main, " . ", |_| false),
            Path::new(r"C:\rec\2026-12-21 18-03-27 - Source.mkv")
        );
        let taken = Path::new(r"C:\rec\2026-12-21 18-03-27 - Cam.mkv");
        assert_eq!(
            path_for(main, "Cam", |p| p == taken),
            Path::new(r"C:\rec\2026-12-21 18-03-27 - Cam (2).mkv")
        );
    }
}
