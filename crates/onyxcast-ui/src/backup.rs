//! The window that saves a backup of everything and reads one in again
//! (`docs/concept.md` §5.63). The core packs and unpacks
//! (`onyxcast_core::save_backup` and its neighbours); here are the threads
//! it runs on, the questions and the restart.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use onyxcast_core::{
    BackupContents, BackupError, LeftOut, LeftOutWhy, LocalTime, Restored, SavedBackup,
    StreamState, Survey, app_dir, cancel_restore, finish_restore, local_time, pending_restore,
    read_backup, save_backup, stage_backup, survey_backup, zip_file,
};
use onyxcast_i18n::{decimal, tr, trn};
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, VecModel};

use crate::docking::{Host, place_near_main, set_rows};
use crate::properties::{Picker, Picks, pick};
use crate::{App, BackupLine, BackupWindow, Shell, current_shell, defer, init_window};

/// The bar moves at most this often.
const STEPS: Duration = Duration::from_millis(100);
/// The most files named that stay out.
const LISTED: usize = 50;

/// Whether the app starts again once it has ended.
static RESTART: AtomicBool = AtomicBool::new(false);

/// Asked by the program after [`crate::run`].
pub fn wants_restart() -> bool {
    RESTART.load(Ordering::Relaxed)
}

#[derive(Default)]
pub(crate) struct State {
    pub(crate) window: RefCell<Option<BackupWindow>>,
    page: RefCell<Page>,
    /// The scenes' files are packed too.
    with_media: Cell<bool>,
    survey: RefCell<Option<Survey>>,
    survey_stop: RefCell<Arc<AtomicBool>>,
    /// Counts the rounds of counting: only the last one's answer counts.
    survey_round: Cell<u64>,
    /// What stayed out of the backup just saved.
    left_out: RefCell<Vec<LeftOut>>,
    work: RefCell<Option<Work>>,
    part: Cell<f32>,
    /// What came of it, and whether it went wrong.
    result: RefCell<(String, bool)>,
    lines: Rc<VecModel<BackupLine>>,
    facts: Rc<VecModel<BackupLine>>,
}

/// The thread at work, and how to end it.
struct Work {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

#[derive(Debug, Clone, Default, PartialEq)]
enum Page {
    #[default]
    Save,
    /// A file, and what is in it once it was read.
    Restore(PathBuf, Option<BackupContents>),
    Waiting(BackupContents),
    Restored(BackupContents, Option<PathBuf>),
}

// --- Texts ------------------------------------------------------------------------

fn date(t: LocalTime) -> String {
    format!("{:04}-{:02}-{:02}", t.year, t.month, t.day)
}

fn now() -> LocalTime {
    local_time(SystemTime::now()).unwrap_or_default()
}

fn size(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    if mb < 999.5 {
        tr!("{0} MB", mb.round().max(1.0))
    } else {
        tr!("{0} GB", decimal(mb / 1e3, 1))
    }
}

fn problem(err: &BackupError) -> String {
    match err {
        BackupError::Read => tr!("The file can't be read.").into(),
        BackupError::NotABackup => tr!("This is not a backup of Onyxcast.").into(),
        BackupError::Newer => {
            tr!("A newer Onyxcast made this backup. Update Onyxcast first, then try again.").into()
        }
        BackupError::Damaged => {
            tr!("The backup is damaged or not complete. If you copied it, copy it again.").into()
        }
        BackupError::Unreadable(name) => tr!(
            "This Onyxcast can't read “{0}” in the backup. Maybe a newer one made it: update Onyxcast, then try again.",
            name
        ),
        BackupError::Suspicious => {
            tr!("This file has things in it that don't belong in a backup, so it isn't used.")
                .into()
        }
        BackupError::Write => tr!("The files can't be written. Choose another folder, or look whether the drive is write-protected.").into(),
        BackupError::Full => tr!("There isn't enough space on the drive.").into(),
        BackupError::Cancelled => tr!("Cancelled. Nothing has changed.").into(),
    }
}

fn why(why: LeftOutWhy) -> &'static str {
    match why {
        LeftOutWhy::Folder => tr!("A folder: copy it yourself"),
        LeftOutWhy::TooBig => tr!("Too big: copy it yourself"),
        LeftOutWhy::Kind => tr!("Neither picture, video, sound nor text"),
        LeftOutWhy::Unreadable => tr!("It can't be read"),
        LeftOutWhy::Name => tr!("Its name isn't possible on every system"),
    }
}

fn line(
    name: impl Into<slint::SharedString>,
    detail: impl Into<slint::SharedString>,
) -> BackupLine {
    BackupLine {
        name: name.into(),
        detail: detail.into(),
    }
}

fn left_out_lines(files: &[LeftOut]) -> Vec<BackupLine> {
    let mut lines: Vec<BackupLine> = (files.iter().take(LISTED))
        .map(|file| line(file.path.as_str(), why(file.why)))
        .collect();
    if let Some(more @ 1..) = files.len().checked_sub(LISTED) {
        lines.push(line(trn!("{n} more", "{n} more", more), ""));
    }
    lines
}

fn survey_text(survey: Option<&Survey>) -> String {
    match survey {
        None => tr!("Counting…").to_owned(),
        Some(survey) if survey.media == 0 => tr!("Your scenes use no such files.").to_owned(),
        Some(survey) => trn!(
            "{n} file, {0}",
            "{n} files, {0}",
            survey.media,
            size(survey.media_bytes)
        ),
    }
}

/// What a file has in it, before it replaces everything.
fn contents_lines(contents: &BackupContents) -> Vec<BackupLine> {
    let names = |names: &[String]| match names {
        [] => tr!("None").to_owned(),
        names => names.join(", "),
    };
    let mut lines = vec![
        line(
            tr!("Backup from {0}", contents.made),
            tr!("Made with Onyxcast {0}", contents.app),
        ),
        line(tr!("Scene collections"), names(&contents.collections)),
        line(tr!("Profiles"), names(&contents.profiles)),
    ];
    if !contents.plugins.is_empty() {
        lines.push(line(tr!("Plugins"), names(&contents.plugins)));
    }
    let files = match contents.media {
        0 => tr!("None: Onyxcast looks for them where they were").to_owned(),
        n => trn!(
            "{n} file, {0}",
            "{n} files, {0}",
            n,
            size(contents.media_bytes)
        ),
    };
    lines.push(line(tr!("Files your scenes use"), files));
    lines
}

/// What a backup never has.
fn to_set_up() -> Vec<BackupLine> {
    vec![
        line(
            tr!("Accounts"),
            tr!(
                "Settings → Accounts & Alerts: log in to Twitch, YouTube, Kick and the tip services."
            ),
        ),
        line(
            tr!("Stream keys"),
            tr!("Settings → Stream: enter the key of every profile and further destination."),
        ),
        line(
            tr!("Devices and folders"),
            tr!(
                "Choose microphone, cameras, captures and the folder for recordings, if they are others here."
            ),
        ),
        line(
            tr!("Browser docks, remote control, VTube Studio"),
            tr!("Enter the docks' addresses and the password, and allow the connection again."),
        ),
        line(
            tr!("Live captions"),
            tr!("Settings → Captions: download the speech recognition again."),
        ),
    ]
}

// --- Showing ----------------------------------------------------------------------

fn show(shell: &Shell) {
    let state = &shell.backup;
    let Some(window) = &*state.window.borrow() else {
        return;
    };
    let page = state.page.borrow();
    let mut facts = Vec::new();
    let mut before = String::new();
    let name = match &*page {
        Page::Save => "save",
        Page::Restore(_, contents) => {
            facts = contents.as_ref().map(contents_lines).unwrap_or_default();
            let contents = contents.as_ref();
            window.set_usable(contents.is_some());
            window.set_other_system(contents.is_some_and(|c| c.other_system));
            "restore"
        }
        Page::Waiting(contents) => {
            window.set_made(contents.made.as_str().into());
            "waiting"
        }
        Page::Restored(contents, kept) => {
            window.set_made(contents.made.as_str().into());
            facts = to_set_up();
            before = (kept.as_deref().and_then(Path::file_name))
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            "restored"
        }
    };
    window.set_page(name.into());
    window.set_before(before.into());
    set_rows(&state.facts, facts);
    window.set_media(state.with_media.get());
    let survey = state.survey.borrow();
    window.set_media_text(survey_text(survey.as_ref()).into());
    // After saving what really stayed out, before it what will.
    let left_out = state.left_out.borrow();
    let expected = (survey.as_ref())
        .filter(|_| state.with_media.get())
        .map(|survey| survey.left_out.as_slice())
        .unwrap_or_default();
    let files = if left_out.is_empty() {
        expected
    } else {
        &left_out
    };
    set_rows(&state.lines, left_out_lines(files));
    window.set_busy(state.work.borrow().is_some());
    window.set_part(state.part.get());
    let (text, failed) = &*state.result.borrow();
    window.set_result(text.as_str().into());
    window.set_failed(*failed);
}

fn say(shell: &Shell, text: impl Into<String>, failed: bool) {
    *shell.backup.result.borrow_mut() = (text.into(), failed);
    show(shell);
}

/// Writes the texts again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    if shell.backup.work.borrow().is_none() {
        *shell.backup.result.borrow_mut() = (String::new(), false);
    }
    show(shell);
}

/// Shows the window at `page`.
fn open(shell: &Shell, page: Page) {
    let state = &shell.backup;
    if state.window.borrow().is_none() {
        let window = match BackupWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the window for backups: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        window.set_left_out(ModelRc::from(state.lines.clone()));
        window.set_facts(ModelRc::from(state.facts.clone()));
        bind_window(&window);
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (520.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (90.0 * scale) as i32)
        });
        *state.window.borrow_mut() = Some(window);
    }
    // Work that goes on keeps its page.
    if state.work.borrow().is_none() {
        *state.page.borrow_mut() = page;
        *state.result.borrow_mut() = (String::new(), false);
        state.left_out.borrow_mut().clear();
    }
    show(shell);
    if let Some(window) = &*state.window.borrow() {
        crate::docking::show(shell, window);
    }
}

fn bind_window(window: &BackupWindow) {
    window.on_choose_media(|on| {
        defer(move |shell| {
            shell.backup.with_media.set(on);
            shell.backup.left_out.borrow_mut().clear();
            show(shell);
        });
    });
    window.on_save(|| defer(choose_target));
    window.on_stop(|| defer(cancel));
    window.on_choose_file(|| defer(choose_file));
    window.on_restore(|| defer(restore));
    window.on_restart(|| defer(restart));
    window.on_cancel_restore(|| defer(forget));
    window.on_open_folder(|| {
        defer(|shell| {
            if let Some(dir) = app_dir() {
                crate::highlights::show_folder(shell, &dir);
            }
        });
    });
    window.on_close_window(|| defer(close));
    window.window().on_close_requested(|| {
        defer(close);
        CloseRequestResponse::HideWindow
    });
}

/// Saving or unpacking goes on without the window.
fn close(shell: &Shell) {
    shell
        .backup
        .survey_stop
        .borrow()
        .store(true, Ordering::Relaxed);
    if let Some(window) = &*shell.backup.window.borrow() {
        let _ = window.hide();
    }
}

/// Ends the work and closes the window for good, as the app quits.
pub(crate) fn stop(shell: &Shell) {
    cancel(shell);
    close(shell);
    let work = shell.backup.work.borrow_mut().take();
    if let Some(work) = work {
        // It notices within a moment, and takes its half file along.
        let _ = work.thread.join();
    }
    shell.backup.window.borrow_mut().take();
}

// --- Work -------------------------------------------------------------------------

fn cancel(shell: &Shell) {
    if let Some(work) = &*shell.backup.work.borrow() {
        work.stop.store(true, Ordering::Relaxed);
    }
}

/// Runs `work` on a thread, which gets a function to say how much is done,
/// and hands what comes of it to `done` on the UI's.
fn run<T: Send + 'static>(
    shell: &Shell,
    work: impl FnOnce(&mut dyn FnMut(f32) -> bool) -> T + Send + 'static,
    done: impl FnOnce(&Shell, T) + Send + 'static,
) {
    let state = &shell.backup;
    if state.work.borrow().is_some() {
        return;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let spawned = std::thread::Builder::new()
        .name("backup".into())
        .spawn(move || {
            let mut told = Instant::now();
            let result = work(&mut |part| {
                if told.elapsed() >= STEPS {
                    told = Instant::now();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(shell) = current_shell() {
                            shell.backup.part.set(part);
                            show(&shell);
                        }
                    });
                }
                !stopped.load(Ordering::Relaxed)
            });
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(shell) = current_shell() {
                    let work = shell.backup.work.borrow_mut().take();
                    if let Some(work) = work {
                        // It has nothing more to do.
                        let _ = work.thread.join();
                    }
                    done(&shell, result);
                    show(&shell);
                }
            });
        });
    match spawned {
        Ok(thread) => {
            state.part.set(0.0);
            *state.work.borrow_mut() = Some(Work { stop, thread });
            *state.result.borrow_mut() = (String::new(), false);
        }
        Err(err) => {
            log::warn!("cannot start a thread for the backup: {err}");
            *state.result.borrow_mut() = (problem(&BackupError::Read), true);
        }
    }
    show(shell);
}

/// Who closed the window hears of it too.
fn tell(shell: &Shell, text: String, failed: bool) {
    let is_open = (shell.backup.window.borrow().as_ref()).is_some_and(|w| w.window().is_visible());
    if !is_open {
        shell.notice(&text);
    }
    say(shell, text, failed);
}

// --- Saving -----------------------------------------------------------------------

/// Opens the window for saving, or brings it up.
pub(crate) fn open_save(shell: &Shell) {
    let is_idle = shell.backup.work.borrow().is_none();
    if is_idle {
        shell.backup.with_media.set(true);
    }
    open(shell, Page::Save);
    if is_idle {
        survey(shell);
    }
}

/// What is in memory only goes to the files first.
fn write_all(shell: &Shell) {
    shell.save_settings();
    crate::docking::save_now(shell);
}

/// Counts the scenes' files away from the UI: they can be on a slow drive.
fn survey(shell: &Shell) {
    let state = &shell.backup;
    let Some(dir) = app_dir() else {
        return;
    };
    write_all(shell);
    let round = state.survey_round.get() + 1;
    state.survey_round.set(round);
    let stop = Arc::new(AtomicBool::new(false));
    (state.survey_stop.replace(stop.clone())).store(true, Ordering::Relaxed);
    *state.survey.borrow_mut() = None;
    let spawned = std::thread::Builder::new()
        .name("backup survey".into())
        .spawn(move || {
            let Some(survey) = survey_backup(&dir, &|| stop.load(Ordering::Relaxed)) else {
                return;
            };
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(shell) = current_shell()
                    && shell.backup.survey_round.get() == round
                {
                    *shell.backup.survey.borrow_mut() = Some(survey);
                    show(&shell);
                }
            });
        });
    if let Err(err) = spawned {
        log::warn!("cannot count the scenes' files: {err}");
    }
    show(shell);
}

fn choose_target(_: &Shell) {
    let name = format!("{}.zip", tr!("Onyxcast backup {0}", date(now())));
    let picker = Picker {
        title: tr!("Save a backup").to_owned(),
        folder: PathBuf::new(),
        filters: vec![(tr!("Backups").to_owned(), vec!["zip".to_owned()])],
        what: Picks::NamedFile(name),
    };
    pick(picker, save_to);
}

fn save_to(shell: &Shell, file: PathBuf) {
    let Some(dir) = app_dir() else {
        return;
    };
    write_all(shell);
    shell.backup.left_out.borrow_mut().clear();
    let media = shell.backup.with_media.get();
    let t = now();
    let made = format!("{} {:02}:{:02}", date(t), t.hour, t.minute);
    let work = move |step: &mut dyn FnMut(f32) -> bool| {
        let file = zip_file(&file);
        let about = (env!("CARGO_PKG_VERSION"), made.as_str());
        let saved = save_backup(&dir, &file, media, about, step);
        (file, saved)
    };
    run(shell, work, |shell, (file, saved)| {
        saved_to(shell, &file, saved)
    });
}

fn saved_to(shell: &Shell, file: &Path, saved: Result<SavedBackup, BackupError>) {
    match saved {
        Ok(saved) => {
            log::info!(
                "backup saved, {} bytes, {} files left out",
                saved.bytes,
                saved.left_out.len()
            );
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            let text = tr!("Saved: “{0}”, {1}", name, size(saved.bytes));
            *shell.backup.left_out.borrow_mut() = saved.left_out;
            tell(shell, text, false);
        }
        Err(err) => {
            let failed = err != BackupError::Cancelled;
            tell(shell, problem(&err), failed);
        }
    }
}

// --- Restoring --------------------------------------------------------------------

/// Asks for a file, or shows the backup that waits already.
pub(crate) fn open_restore(shell: &Shell) {
    if shell.backup.work.borrow().is_some() {
        let page = shell.backup.page.borrow().clone();
        open(shell, page);
        return;
    }
    match app_dir().and_then(|dir| pending_restore(&dir)) {
        Some(contents) => open(shell, Page::Waiting(contents)),
        None => choose_file(shell),
    }
}

fn choose_file(_: &Shell) {
    let picker = Picker {
        title: tr!("Restore a backup").to_owned(),
        folder: PathBuf::new(),
        filters: vec![(tr!("Backups").to_owned(), vec!["zip".to_owned()])],
        what: Picks::File,
    };
    pick(picker, |shell, file| {
        open(shell, Page::Restore(file.clone(), None));
        let work = {
            let file = file.clone();
            move |_: &mut dyn FnMut(f32) -> bool| read_backup(&file)
        };
        run(shell, work, |shell, read| match read {
            Ok(contents) => {
                *shell.backup.page.borrow_mut() = Page::Restore(file, Some(contents));
            }
            Err(err) => say(shell, problem(&err), true),
        });
    });
}

/// Whether something runs that a restart would end.
fn is_on_air(shell: &Shell) -> bool {
    let app = shell.main.global::<App>();
    *shell.live.stream.borrow() != StreamState::Idle
        || app.get_recording()
        || app.get_replay_state() != "idle"
        || app.get_vcam_active()
}

/// Says so if [`is_on_air`].
fn refuses_on_air(shell: &Shell) -> bool {
    let refuses = is_on_air(shell);
    if refuses {
        let text =
            tr!("First stop the stream, the recording, the replay buffer and the virtual camera.");
        say(shell, text, true);
    }
    refuses
}

/// Unpacks the file shown; it waits for the next start then.
fn restore(shell: &Shell) {
    if refuses_on_air(shell) {
        return;
    }
    let file = match &*shell.backup.page.borrow() {
        Page::Restore(file, Some(_)) => file.clone(),
        _ => return,
    };
    let Some(dir) = app_dir() else {
        return;
    };
    let t = now();
    let stamp = format!("{}_{:02}-{:02}-{:02}", date(t), t.hour, t.minute, t.second);
    let work = move |step: &mut dyn FnMut(f32) -> bool| stage_backup(&dir, &file, &stamp, step);
    run(shell, work, |shell, staged| match staged {
        Ok(contents) => {
            log::info!("a backup is unpacked and waits for the next start");
            let text =
                tr!("The backup is ready. It takes effect when Onyxcast starts the next time.");
            *shell.backup.page.borrow_mut() = Page::Waiting(contents);
            tell(shell, text.into(), false);
            // The page says the same.
            say(shell, "", false);
            crate::settings_window::fill_backup(shell);
        }
        Err(err) => {
            let failed = err != BackupError::Cancelled;
            tell(shell, problem(&err), failed);
        }
    });
}

/// The backup doesn't wait any more.
fn forget(shell: &Shell) {
    let Some(dir) = app_dir() else {
        return;
    };
    match cancel_restore(&dir) {
        Ok(()) => {
            close(shell);
            shell.notice(tr!("The backup isn't restored. Everything stays as it is."));
        }
        Err(err) => {
            log::warn!("cannot remove the unpacked backup: {err}");
            say(
                shell,
                tr!("Couldn't remove the unpacked files: {0}", err),
                true,
            );
        }
    }
    crate::settings_window::fill_backup(shell);
}

/// Ends the app as closing its main window does; the program starts it
/// again.
fn restart(shell: &Shell) {
    if refuses_on_air(shell) {
        return;
    }
    RESTART.store(true, Ordering::Relaxed);
    crate::tray::quit(shell);
}

/// The time of the backup that waits, for the settings; or empty.
pub(crate) fn waits() -> String {
    app_dir()
        .and_then(|dir| pending_restore(&dir))
        .map(|contents| contents.made)
        .unwrap_or_default()
}

// --- At the start -----------------------------------------------------------------

/// Exchanges the app's files for those of a backup that waits. Before
/// anything reads or writes one of them.
pub(crate) fn at_start() -> Option<Restored> {
    finish_restore(&app_dir()?, &date(now()))
}

/// Says what came of [`at_start`], once the main window is there. `quiet`:
/// a game is in front, so no window opens.
pub(crate) fn started(shell: &Shell, restored: Option<Restored>, quiet: bool) {
    match restored {
        None => {}
        Some(Restored::Done { contents, before }) => {
            shell.notice(&tr!("The backup from {0} is restored.", contents.made));
            if !quiet {
                open(shell, Page::Restored(contents, before));
            }
        }
        Some(Restored::Failed) => {
            shell.notice(tr!("The backup couldn't be restored: a file was in use. Everything is as before; try it again."));
        }
        Some(Restored::Stuck { before }) => {
            let folder = before.display();
            shell.notice(&tr!("Restoring the backup failed, and some of your files are still in {0}. Start Onyxcast again to bring them back.", folder));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_counts() {
        assert_eq!(size(10), "1 MB");
        assert_eq!(size(340_400_000), "340 MB");
        assert_eq!(size(1_260_000_000), "1.3 GB");
        assert_eq!(survey_text(None), "Counting…");
        let mut survey = Survey {
            media: 1,
            media_bytes: 5_000_000,
            left_out: Vec::new(),
        };
        assert_eq!(survey_text(Some(&survey)), "1 file, 5 MB");
        survey.media = 12;
        assert_eq!(survey_text(Some(&survey)), "12 files, 5 MB");
    }

    #[test]
    fn a_long_list_is_cut_short() {
        let file = LeftOut {
            path: "C:/Pictures".into(),
            why: LeftOutWhy::Folder,
        };
        let lines = left_out_lines(&vec![file.clone(); LISTED]);
        assert_eq!(lines.len(), LISTED);
        assert_eq!(lines[0].name, "C:/Pictures");
        let lines = left_out_lines(&vec![file; LISTED + 7]);
        assert_eq!(lines.len(), LISTED + 1);
        assert_eq!(lines[LISTED].name, "7 more");
    }

    #[test]
    fn the_question_names_what_is_in_the_file() {
        let mut contents = BackupContents {
            made: "2026-12-30 14:03".into(),
            app: "0.2.0".into(),
            collections: vec!["Show".into(), "Talk".into()],
            ..BackupContents::default()
        };
        let lines = contents_lines(&contents);
        assert_eq!(lines[0].name, "Backup from 2026-12-30 14:03");
        assert_eq!(lines[1].detail, "Show, Talk");
        assert_eq!(lines[2].detail, "None");
        assert_eq!(lines.len(), 4);
        contents.plugins.push("hello".into());
        contents.media = 2;
        contents.media_bytes = 2_000_000;
        let lines = contents_lines(&contents);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[4].detail, "2 files, 2 MB");
    }
}
