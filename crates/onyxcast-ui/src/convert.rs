//! The window that makes older recordings into MP4s (`docs/concept.md`
//! §5.46). The core knows which there are and converts one; this module
//! has the list, and a thread that takes the chosen ones one after another.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use onyxcast_core::{ConvertError, OldRecording, convert_to_mp4, old_recordings, recordings_dir};
use onyxcast_i18n::{tr, trn};
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, VecModel};

use crate::docking::{Host, place_near_main, set_rows};
use crate::properties::{Picker, Picks, pick_some};
use crate::{ConvertRow, ConvertWindow, Shell, current_shell, defer, init_window};

/// The most the list shows of the folder.
const LISTED: usize = 200;
/// The bar moves at most this often.
const STEPS: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(crate) struct State {
    pub(crate) window: RefCell<Option<ConvertWindow>>,
    rows: Rc<VecModel<ConvertRow>>,
    files: RefCell<Vec<File>>,
    looking: Cell<bool>,
    /// Since when a recording runs.
    recording: Cell<Option<SystemTime>>,
    work: RefCell<Option<Work>>,
}

/// The thread that converts, and how to end it.
struct Work {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

#[derive(Debug, Clone, PartialEq)]
struct File {
    path: PathBuf,
    bytes: u64,
    chosen: bool,
    progress: Progress,
}

#[derive(Debug, Clone, PartialEq)]
enum Progress {
    No,
    Waits,
    Runs(f32),
    Done(PathBuf),
    Failed(ConvertError),
}

impl File {
    fn new(path: PathBuf, bytes: u64) -> Self {
        Self {
            path,
            bytes,
            chosen: false,
            progress: Progress::No,
        }
    }

    fn is_done(&self) -> bool {
        matches!(self.progress, Progress::Done(_))
    }

    /// The next click on the button converts it.
    fn is_next(&self) -> bool {
        self.chosen && !self.is_done()
    }
}

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn problem(err: ConvertError) -> &'static str {
    match err {
        ConvertError::Open => tr!("It can't be read, or the folder can't be written to."),
        ConvertError::Broken => {
            tr!("It couldn't be converted: the file is damaged, or MP4 can't hold what is in it.")
        }
        ConvertError::Full => tr!("There isn't enough space on the drive."),
        ConvertError::Cancelled => tr!("Stopped"),
    }
}

fn row(file: &File) -> ConvertRow {
    let part = match file.progress {
        Progress::Runs(part) => Some(part),
        _ => None,
    };
    let detail = match &file.progress {
        Progress::No => {
            let size = file.bytes as f64 / 1e6;
            tr!("{0} MB", size.round().max(1.0))
        }
        Progress::Waits => tr!("Waiting").to_owned(),
        Progress::Runs(part) => tr!("Converting: {0} %", (part * 100.0).floor()),
        Progress::Done(to) => tr!("Done: {0}", name(to)),
        Progress::Failed(err) => problem(*err).to_owned(),
    };
    ConvertRow {
        name: name(&file.path).into(),
        detail: detail.into(),
        chosen: file.chosen,
        running: part.is_some(),
        part: part.unwrap_or(0.0),
        done: file.is_done(),
        failed: matches!(&file.progress, Progress::Failed(err) if *err != ConvertError::Cancelled),
    }
}

/// The folder's files now, after those already in the list: what was added
/// from elsewhere and what was converted stay, and so does what is chosen.
fn merged(old: &[File], found: Vec<OldRecording>) -> Vec<File> {
    let mut files: Vec<File> = (old.iter())
        .filter(|file| {
            file.chosen || file.progress != Progress::No || {
                found.iter().any(|f| f.file == file.path)
            }
        })
        .cloned()
        .collect();
    let known: Vec<PathBuf> = files.iter().map(|file| file.path.clone()).collect();
    let new = (found.into_iter()).filter(|found| !known.contains(&found.file));
    // Newest first: what is new goes above.
    files.splice(0..0, new.map(|found| File::new(found.file, found.bytes)));
    files
}

fn show(shell: &Shell) {
    let state = &shell.convert;
    let files = state.files.borrow();
    set_rows(&state.rows, files.iter().map(row).collect());
    let Some(window) = &*state.window.borrow() else {
        return;
    };
    let chosen = files.iter().filter(|file| file.is_next()).count();
    window.set_chosen(chosen as i32);
    let open = files.iter().filter(|file| !file.is_done()).count();
    window.set_all_chosen(chosen > 0 && chosen == open);
    window.set_action(
        match chosen {
            0 => tr!("Convert").to_owned(),
            n => trn!("Convert {n} recording", "Convert {n} recordings", n),
        }
        .into(),
    );
    window.set_busy(state.work.borrow().is_some());
    window.set_looking(state.looking.get());
}

/// Writes the texts again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    show(shell);
}

/// A recording began or ended: its files aren't offered while they grow.
pub(crate) fn recording(shell: &Shell, on: bool) {
    let state = &shell.convert;
    if on == state.recording.get().is_some() {
        return;
    }
    // Its files are made a moment before the app hears of it.
    let since = SystemTime::now() - Duration::from_secs(5);
    state.recording.set(on.then_some(since));
    let is_open = (state.window.borrow().as_ref()).is_some_and(|w| w.window().is_visible());
    if !on && is_open {
        look(shell);
    }
}

// --- The window -------------------------------------------------------------------

/// Opens the window, or brings it up.
pub(crate) fn open(shell: &Shell) {
    let state = &shell.convert;
    if state.window.borrow().is_none() {
        let window = match ConvertWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the window for converting: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.set_files(ModelRc::from(state.rows.clone()));
        bind_window(&window);
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (560.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (90.0 * scale) as i32)
        });
        *state.window.borrow_mut() = Some(window);
    }
    if state.work.borrow().is_none() {
        // A new round: what was done or chosen last time is over.
        state.files.borrow_mut().clear();
        look(shell);
    }
    show(shell);
    if let Some(window) = &*state.window.borrow() {
        crate::docking::show(shell, window);
    }
}

fn bind_window(window: &ConvertWindow) {
    window.on_choose(|index, on| {
        defer(move |shell| {
            choose(shell, |i| i32::try_from(i) == Ok(index), on);
        });
    });
    window.on_choose_all(|on| defer(move |shell| choose(shell, |_| true, on)));
    window.on_add(|| defer(add));
    window.on_convert(|| defer(convert));
    window.on_stop(|| defer(cancel));
    window.on_open_folder(|| defer(crate::highlights::open_folder));
    window.on_close_window(|| defer(close));
    window.window().on_close_requested(|| {
        defer(close);
        CloseRequestResponse::HideWindow
    });
}

/// Goes on converting without the window.
fn close(shell: &Shell) {
    if let Some(window) = &*shell.convert.window.borrow() {
        let _ = window.hide();
    }
}

/// Ends the work and closes the window, as the app quits.
pub(crate) fn stop(shell: &Shell) {
    cancel(shell);
    if let Some(work) = shell.convert.work.borrow_mut().take() {
        // It notices within a moment, and takes its half file along.
        let _ = work.thread.join();
    }
    if let Some(window) = shell.convert.window.borrow_mut().take() {
        let _ = window.hide();
    }
}

fn choose(shell: &Shell, which: impl Fn(usize) -> bool, on: bool) {
    if shell.convert.work.borrow().is_none() {
        let mut files = shell.convert.files.borrow_mut();
        for (i, file) in files.iter_mut().enumerate() {
            if which(i) && !file.is_done() {
                file.chosen = on;
            }
        }
    }
    show(shell);
}

/// Reads the folder away from the UI: it can be on a slow drive.
fn look(shell: &Shell) {
    let folder = recordings_dir(&shell.profile.borrow(), &shell.recordings_dir);
    let before = shell.convert.recording.get();
    shell.convert.looking.set(true);
    let spawned = std::thread::Builder::new()
        .name("recordings".into())
        .spawn(move || {
            let mut found = old_recordings(&folder, before);
            found.truncate(LISTED);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(shell) = current_shell() {
                    let state = &shell.convert;
                    state.looking.set(false);
                    let files = merged(&state.files.borrow(), found);
                    *state.files.borrow_mut() = files;
                    show(&shell);
                }
            });
        });
    if let Err(err) = spawned {
        log::warn!("cannot look for recordings: {err}");
        shell.convert.looking.set(false);
    }
}

fn add(shell: &Shell) {
    let picker = Picker {
        title: tr!("Recordings to convert").to_owned(),
        folder: recordings_dir(&shell.profile.borrow(), &shell.recordings_dir),
        filters: vec![(
            tr!("Videos").to_owned(),
            ["mkv", "flv", "ts", "mov", "mp4", "m4v"]
                .map(str::to_owned)
                .to_vec(),
        )],
        what: Picks::Files,
    };
    pick_some(picker, |shell, paths| {
        {
            let mut files = shell.convert.files.borrow_mut();
            for path in paths.into_iter().rev() {
                if let Some(file) = files.iter_mut().find(|file| file.path == path) {
                    file.chosen = !file.is_done();
                    continue;
                }
                let bytes = std::fs::metadata(&path).map_or(0, |about| about.len());
                let mut file = File::new(path, bytes);
                file.chosen = true;
                files.insert(0, file);
            }
        }
        show(shell);
    });
}

// --- The work ---------------------------------------------------------------------

fn convert(shell: &Shell) {
    let state = &shell.convert;
    if state.work.borrow().is_some() {
        return;
    }
    let paths: Vec<PathBuf> = {
        let mut files = state.files.borrow_mut();
        (files.iter_mut())
            .filter(|file| file.is_next())
            .map(|file| {
                file.progress = Progress::Waits;
                file.path.clone()
            })
            .collect()
    };
    if paths.is_empty() {
        return;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let spawned = std::thread::Builder::new()
        .name("convert".into())
        .spawn(move || work(paths, &stopped));
    match spawned {
        Ok(thread) => *state.work.borrow_mut() = Some(Work { stop, thread }),
        Err(err) => {
            log::warn!("cannot convert recordings: {err}");
            for file in &mut *state.files.borrow_mut() {
                if file.progress == Progress::Waits {
                    file.progress = Progress::No;
                }
            }
        }
    }
    show(shell);
}

fn cancel(shell: &Shell) {
    if let Some(work) = &*shell.convert.work.borrow() {
        work.stop.store(true, Ordering::Relaxed);
    }
}

/// On the thread.
fn work(paths: Vec<PathBuf>, stop: &AtomicBool) {
    let (mut done, mut failed) = (0, 0);
    for path in paths {
        let result = if stop.load(Ordering::Relaxed) {
            Err(ConvertError::Cancelled)
        } else {
            tell(&path, Progress::Runs(0.0));
            let mut told = Instant::now();
            convert_to_mp4(&path, &mut |part| {
                if told.elapsed() >= STEPS {
                    told = Instant::now();
                    tell(&path, Progress::Runs(part));
                }
                !stop.load(Ordering::Relaxed)
            })
        };
        let progress = match result {
            Ok(to) => {
                done += 1;
                Progress::Done(to)
            }
            Err(err) => {
                if err != ConvertError::Cancelled {
                    log::warn!("a recording couldn't be converted: {err:?}");
                    failed += 1;
                }
                Progress::Failed(err)
            }
        };
        tell(&path, progress);
    }
    log::info!("{done} recordings converted to MP4, {failed} not");
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(shell) = current_shell() {
            finished(&shell, done, failed);
        }
    });
}

fn tell(path: &Path, progress: Progress) {
    let path = path.to_owned();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(shell) = current_shell() {
            let mut files = shell.convert.files.borrow_mut();
            if let Some(file) = files.iter_mut().find(|file| file.path == path) {
                file.progress = progress;
            }
            drop(files);
            show(&shell);
        }
    });
}

fn finished(shell: &Shell, done: usize, failed: usize) {
    let state = &shell.convert;
    if let Some(work) = state.work.borrow_mut().take() {
        // It has nothing more to do.
        let _ = work.thread.join();
    }
    // Who closed the window hears of it too.
    let is_open = (state.window.borrow().as_ref()).is_some_and(|w| w.window().is_visible());
    if !is_open && done + failed > 0 {
        let mut text = Vec::new();
        if done > 0 {
            text.push(trn!(
                "{n} recording is an MP4 now.",
                "{n} recordings are MP4s now.",
                done
            ));
        }
        if failed > 0 {
            text.push(trn!(
                "{n} recording couldn't be converted.",
                "{n} recordings couldn't be converted.",
                failed
            ));
        }
        shell.notice(&text.join(" "));
    }
    show(shell);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(name: &str) -> OldRecording {
        OldRecording {
            file: name.into(),
            bytes: 3_400_000,
            at: SystemTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn a_new_look_keeps_what_was_chosen_and_done() {
        let first = merged(&[], vec![found("b.mkv"), found("a.mkv")]);
        let names = |files: &[File]| files.iter().map(|f| name(&f.path)).collect::<Vec<_>>();
        assert_eq!(names(&first), ["b.mkv", "a.mkv"]);

        let mut files = first;
        files[0].chosen = true;
        files[1].progress = Progress::Done("a.mp4".into());
        files.push(File::new("gone.mkv".into(), 1));
        // `a` has an MP4 now, so the folder no longer offers it.
        let files = merged(&files, vec![found("c.mkv"), found("b.mkv")]);
        assert_eq!(names(&files), ["c.mkv", "b.mkv", "a.mkv"]);
        assert!(files[1].is_next() && !files[2].is_next());
    }

    #[test]
    fn rows_say_what_happens() {
        let mut file = File::new("D:/rec/a.mkv".into(), 3_400_000);
        assert_eq!(row(&file).name, "a.mkv");
        assert_eq!(row(&file).detail, "3 MB");
        file.progress = Progress::Runs(0.456);
        assert_eq!(row(&file).detail, "Converting: 45 %");
        assert!(row(&file).running);
        file.progress = Progress::Done("D:/rec/a (2).mp4".into());
        assert_eq!(row(&file).detail, "Done: a (2).mp4");
        assert!(row(&file).done);
        file.progress = Progress::Failed(ConvertError::Full);
        assert!(row(&file).failed);
        // The user's own doing isn't a problem.
        file.progress = Progress::Failed(ConvertError::Cancelled);
        assert!(!row(&file).failed);
    }
}
