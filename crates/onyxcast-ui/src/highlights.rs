//! The Highlights panel and the Trim window (`docs/concept.md` §5.42):
//! saved replays as a list, played into the stream, trimmed and deleted.
//! The core plays them; this module has the files' names and the part that
//! is kept.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    Clip, ClipLook, ClipPart, ClipPlace, ClipTime, Command, CutError, PreviewWindow, SavedReplay,
    UPRIGHT_ZOOM_MAX, UprightExport, UprightLayout, UprightLook, cut_video, move_to_recycle_bin,
    recordings_dir, saved_replays,
};
use onyxcast_i18n::{decimal, tr};
use slint::{CloseRequestResponse, ComponentHandle, ModelRc, Timer, VecModel};

use crate::confirm::{self, Kind};
use crate::docking::{Host, place_near_main};
use crate::{App, ClipRow, Shell, TrimWindow, current_shell, defer, init_window, native_handle};

/// The most the list shows.
const LISTED: usize = 200;
/// The shortest part that can be kept, in milliseconds.
const SHORTEST: u64 = 500;
/// While a handle is dragged the picture follows this often.
const SEEKS: Duration = Duration::from_millis(80);
/// For so long after a jump the player may still tell the old place.
const SETTLES: Duration = Duration::from_millis(400);

#[derive(Default)]
pub(crate) struct State {
    /// Newest first.
    files: RefCell<Vec<SavedReplay>>,
    /// `App.clips`.
    rows: Rc<VecModel<ClipRow>>,
    /// The file in the stream.
    plays: RefCell<Option<PathBuf>>,
    /// The folder was read at least once.
    looked: Cell<bool>,
    pub(crate) window: RefCell<Option<TrimWindow>>,
    trim: RefCell<Option<Trim>>,
    /// The native view, kept for the app's life once made: the core may
    /// still render into it for a moment after a detach.
    view: RefCell<Option<PreviewWindow>>,
    attached: Cell<bool>,
    size: Cell<(i32, i32)>,
    /// Where to jump next, and the timer that does.
    wanted: Cell<Option<u64>>,
    seeks: Timer,
    /// The Trim window shows clips as upright videos.
    upright: Cell<bool>,
    grabbed: Cell<Option<Grabbed>>,
    /// The clip that becomes an upright video, and how much of it did.
    exports: RefCell<Option<(PathBuf, f32)>>,
}

/// Where the picture of an upright video was grabbed.
#[derive(Clone, Copy)]
struct Grabbed {
    /// The look then.
    look: UprightLook,
    /// It is the camera, not the game.
    camera: bool,
    at: (f32, f32),
}

/// The clip in the Trim window. Times are in milliseconds.
struct Trim {
    file: PathBuf,
    time: ClipTime,
    part: Part,
    /// When it last jumped.
    jumped: Option<Instant>,
    saving: bool,
}

/// What is kept of a clip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Part {
    from: u64,
    to: u64,
}

impl Part {
    fn is_whole(self, length: u64) -> bool {
        self.from == 0 && self.to >= length
    }

    /// The start is moved, but never too close to the end.
    fn begin(self, at: u64) -> Self {
        Self {
            from: at.min(self.to.saturating_sub(SHORTEST)),
            ..self
        }
    }

    /// For file names.
    fn name(self) -> String {
        format!("({}-{})", time_name(self.from), time_name(self.to))
    }

    fn finish(self, at: u64, length: u64) -> Self {
        Self {
            to: at.max(self.from + SHORTEST).min(length),
            ..self
        }
    }
}

/// `1:05.3`, in German `1:05,3`
fn time_text(ms: u64) -> String {
    let tenths = ms / 100;
    let (minutes, seconds) = (tenths / 600, tenths % 600);
    let seconds = decimal(seconds as f64 / 10.0, 1);
    format!("{minutes}:{seconds:0>4}")
}

/// `1m05s`, for file names.
fn time_name(ms: u64) -> String {
    let seconds = ms / 1000;
    format!("{}m{:02}s", seconds / 60, seconds % 60)
}

/// What the list calls a file: `Replay 2026-12-25 14-03-22.mkv` is
/// `2026-12-25 14:03:22`.
fn shown_name(file: &Path) -> String {
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    let name = stem.strip_prefix("Replay ").unwrap_or(&stem);
    let is_time = |text: &str| {
        text.len() == 8
            && (text.bytes().enumerate()).all(|(i, b)| {
                if i % 3 == 2 {
                    b == b'-'
                } else {
                    b.is_ascii_digit()
                }
            })
    };
    match (name.get(..11), name.get(11..19), name.get(19..)) {
        (Some(date), Some(time), Some(rest)) if is_time(time) => {
            format!("{date}{}{rest}", time.replace('-', ":"))
        }
        _ => name.to_owned(),
    }
}

/// A free name for an upright video of a part of `file` (or of all of it),
/// beside it.
fn upright_name(file: &Path, part: Option<Part>, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let part = part.map_or(String::new(), |part| format!(" {}", part.name()));
    free_name(file, &format!("{part} Vertical"), "mp4", taken)
}

/// A free name for a part of `file`, beside it.
fn cut_name(file: &Path, part: Part, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let ending = file.extension().unwrap_or_default().to_string_lossy();
    free_name(file, &format!(" {}", part.name()), &ending, taken)
}

fn free_name(file: &Path, more: &str, ending: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let stem = file.file_stem().unwrap_or_default().to_string_lossy();
    let named = |number: u32| {
        let number = match number {
            1 => String::new(),
            n => format!(" {n}"),
        };
        file.with_file_name(format!("{stem}{more}{number}.{ending}"))
    };
    (1..1000)
        .map(named)
        .find(|name| !taken(name))
        .unwrap_or_else(|| named(1000))
}

fn row(file: &SavedReplay, plays: Option<&Path>) -> ClipRow {
    let name = shown_name(&file.file);
    let size = tr!("{0} MB", (file.bytes as f64 / 1e6).round().max(1.0));
    // What was cut out goes below: narrow panels would leave it out.
    let (name, detail) = match name.split_once(" (") {
        Some((name, part)) => (name, format!("{} · {size}", part.replacen(')', "", 1))),
        None => (name.as_str(), size),
    };
    ClipRow {
        path: file.file.to_string_lossy().as_ref().into(),
        name: name.into(),
        detail: detail.into(),
        playing: plays == Some(&*file.file),
    }
}

fn show_rows(shell: &Shell) {
    let state = &shell.highlights;
    let plays = state.plays.borrow();
    let rows: Vec<_> = (state.files.borrow().iter())
        .map(|file| row(file, plays.as_deref()))
        .collect();
    state.rows.set_vec(rows);
}

/// Writes the texts again, after the language changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    show_rows(shell);
    show_trim(shell);
}

/// The folder replays go to.
fn folder(shell: &Shell) -> PathBuf {
    recordings_dir(&shell.profile.borrow(), &shell.recordings_dir)
}

/// Reads the folder again, away from the UI: it can be on a slow drive.
pub(crate) fn look(shell: &Shell) {
    shell.highlights.looked.set(true);
    let folder = folder(shell);
    let spawned = std::thread::Builder::new()
        .name("highlights".into())
        .spawn(move || {
            let mut files = saved_replays(&folder);
            files.truncate(LISTED);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(shell) = current_shell() {
                    *shell.highlights.files.borrow_mut() = files;
                    show_rows(&shell);
                }
            });
        });
    if let Err(err) = spawned {
        log::warn!("cannot look for replays: {err}");
    }
}

/// Tells the core how clips play.
pub(crate) fn start(shell: &Shell) {
    let look = shell.settings.borrow().highlights.clone();
    shell.commands.send(Command::SetClipLook(look));
}

/// The hotkey.
pub(crate) fn play_or_stop(shell: &Shell) {
    shell
        .commands
        .send(if shell.highlights.plays.borrow().is_some() {
            Command::StopClip
        } else {
            Command::PlayLastReplay { secs: 0 }
        });
}

/// A replay was saved, or the folder is another one: the list follows, if
/// anybody saw it yet.
pub(crate) fn changed(shell: &Shell) {
    if shell.highlights.looked.get() {
        look(shell);
    }
}

/// The core plays a clip in the stream, or none any more.
pub(crate) fn playing(shell: &Shell, file: Option<PathBuf>) {
    shell.each_app(|app| app.set_clip_on(file.is_some()));
    *shell.highlights.plays.borrow_mut() = file;
    show_rows(shell);
    show_trim(shell);
}

pub(crate) fn bind_app(shell: &Shell, app: &App) {
    let look_now = shell.settings.borrow().highlights.clone();
    app.set_clips(ModelRc::from(shell.highlights.rows.clone()));
    app.set_clip_on(shell.highlights.plays.borrow().is_some());
    set_look(app, &look_now);
    app.on_clips_look(|| defer(look));
    app.on_clip_play(|path| {
        defer(move |shell| {
            shell.commands.send(Command::PlayClip(Clip {
                file: path.as_str().into(),
                part: ClipPart::All,
            }));
        });
    });
    app.on_clip_play_last(|| {
        defer(|shell| shell.commands.send(Command::PlayLastReplay { secs: 0 }));
    });
    app.on_clip_stop(|| defer(|shell| shell.commands.send(Command::StopClip)));
    app.on_clip_trim(|path| defer(move |shell| open(shell, Path::new(path.as_str()))));
    app.on_clip_delete(|path| defer(move |shell| ask_delete(shell, Path::new(path.as_str()))));
    app.on_clips_folder(|| defer(open_folder));
    app.on_set_clip_place(|i| {
        defer(move |shell| {
            let place = (usize::try_from(i).ok()).and_then(|i| ClipPlace::ALL.get(i).copied());
            change_look(shell, true, |look| look.place = place.unwrap_or_default());
        });
    });
    app.on_set_clip_volume(|volume, done| {
        defer(move |shell| change_look(shell, done, |look| look.volume = volume));
    });
    app.on_set_clip_heard(|heard| {
        defer(move |shell| change_look(shell, true, |look| look.heard = heard));
    });
}

fn set_look(app: &App, look: &ClipLook) {
    let place = ClipPlace::ALL.iter().position(|p| *p == look.place);
    app.set_clip_place(place.unwrap_or(0) as i32);
    app.set_clip_volume(look.volume.clamp(0.0, 1.0));
    app.set_clip_heard(look.heard);
}

/// `done`: it is also saved, not only heard (a slider being dragged).
fn change_look(shell: &Shell, done: bool, change: impl FnOnce(&mut ClipLook)) {
    let look = {
        let mut settings = shell.settings.borrow_mut();
        change(&mut settings.highlights);
        settings.highlights.clone()
    };
    if done {
        shell.each_app(|app| set_look(app, &look));
        shell.save_settings();
    }
    shell.commands.send(Command::SetClipLook(look));
}

pub(crate) fn open_folder(shell: &Shell) {
    show_folder(shell, &folder(shell));
}

/// Shows a folder in Explorer or the Finder.
pub(crate) fn show_folder(shell: &Shell, folder: &Path) {
    // Explorer opens Documents for a folder that isn't there.
    let opened = std::fs::create_dir_all(folder).and_then(|()| {
        std::process::Command::new(if cfg!(windows) {
            "explorer.exe"
        } else {
            "/usr/bin/open"
        })
        .arg(folder)
        .spawn()
    });
    if let Err(err) = opened {
        shell.notice(&tr!("Could not open {0}: {1}", folder.display(), err));
    }
}

fn ask_delete(shell: &Shell, file: &Path) {
    let file = file.to_owned();
    confirm::ask(
        shell,
        tr!("Delete clip"),
        &tr!(
            "Move “{0}” to the recycle bin?",
            file.file_name().unwrap_or_default().to_string_lossy()
        ),
        Kind::Deletes(tr!("Delete")),
        move |shell| delete(shell, file),
    );
}

fn delete(shell: &Shell, file: PathBuf) {
    let state = &shell.highlights;
    // The players let go of the file first.
    if state.plays.borrow().as_ref() == Some(&file) {
        shell.commands.send(Command::StopClip);
    }
    let trims = (state.trim.borrow().as_ref()).is_some_and(|trim| trim.file == file);
    if trims {
        close(shell);
    }
    let exports = (state.exports.borrow().as_ref()).is_some_and(|(of, _)| *of == file);
    if exports {
        shell.commands.send(Command::CancelUpright);
    }
    let spawned = std::thread::Builder::new()
        .name("delete clip".into())
        .spawn(move || {
            // They need a moment for that.
            let gone = (0..12).any(|i| {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(250));
                }
                move_to_recycle_bin(&file) || !file.exists()
            });
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(shell) = current_shell() {
                    if !gone {
                        shell.notice(tr!("The clip could not be deleted: is it open elsewhere?"));
                    }
                    look(&shell);
                }
            });
        });
    if let Err(err) = spawned {
        log::warn!("cannot delete a clip: {err}");
    }
}

// --- The Trim window -------------------------------------------------------------

fn open(shell: &Shell, file: &Path) {
    let state = &shell.highlights;
    // Deleted or moved outside of Onyxcast since the list was read.
    if matches!(file.try_exists(), Ok(false)) {
        shell.notice(&tr!("“{0}” is gone", shown_name(file)));
        look(shell);
        return;
    }
    if state.window.borrow().is_none() {
        let window = match TrimWindow::new() {
            Ok(window) => window,
            Err(err) => {
                log::error!("cannot open the trim window: {err}");
                return;
            }
        };
        init_window(shell, &window, Host::Main);
        bind_window(&window);
        place_near_main(shell, window.window(), |(x, y, width, _), scale| {
            let own = (760.0 * scale) as i32;
            (x + ((width - own) / 2).max(0), y + (80.0 * scale) as i32)
        });
        *state.window.borrow_mut() = Some(window);
    }
    state.wanted.set(None);
    *state.trim.borrow_mut() = Some(Trim {
        file: file.to_owned(),
        time: ClipTime::default(),
        part: Part::default(),
        jumped: None,
        saving: false,
    });
    if let Some(window) = &*state.window.borrow() {
        window.set_name(shown_name(file).into());
        window.set_note("".into());
        crate::docking::show(shell, window);
        window.invoke_focus_keys();
    }
    show_trim(shell);
    shell
        .commands
        .send(Command::OpenClip(Some(file.to_owned())));
    // Upright only once its shape is known.
    show_upright(shell);
    attach(shell, 0);
}

pub(crate) fn close(shell: &Shell) {
    let state = &shell.highlights;
    if let Some(window) = &*state.window.borrow() {
        let _ = window.hide();
    }
    if let Some(view) = &*state.view.borrow() {
        view.set_visible(false);
    }
    state.wanted.set(None);
    if state.trim.borrow_mut().take().is_some() {
        shell.commands.send(Command::OpenClip(None));
    }
    if state.attached.replace(false) {
        shell.commands.send(Command::DetachClipView);
    }
}

/// Makes the native view (once) and hands it to the core. The window gets
/// its native window a moment after it is shown, so this retries briefly.
fn attach(shell: &Shell, attempt: u32) {
    let state = &shell.highlights;
    if state.attached.get() {
        return place(shell);
    }
    if state.trim.borrow().is_none() {
        // Closed again already.
        return;
    }
    let handle = (state.window.borrow().as_ref()).and_then(|w| native_handle(w.window()));
    let Some(handle) = handle else {
        if attempt < 50 {
            Timer::single_shot(Duration::from_millis(20), move || {
                if let Some(shell) = current_shell() {
                    attach(&shell, attempt + 1);
                }
            });
        } else {
            log::error!("the trim window has no native handle");
        }
        return;
    };
    if state.view.borrow().is_none() {
        match PreviewWindow::new(handle, |_| {}) {
            Ok(view) => *state.view.borrow_mut() = Some(view),
            Err(err) => {
                log::error!("cannot create the clip's view: {err}");
                shell.notice(&tr!("Preview unavailable: {0}", err));
                return;
            }
        }
    }
    let Some(window) = state.view.borrow().as_ref().map(PreviewWindow::handle) else {
        return;
    };
    let (width, height) =
        (state.window.borrow().as_ref()).map_or((1, 1), |w| (w.get_px_width(), w.get_px_height()));
    state.size.set((width, height));
    shell.commands.send(Command::AttachClipView {
        window,
        width: width.max(1) as u32,
        height: height.max(1) as u32,
    });
    state.attached.set(true);
    place(shell);
}

/// Puts the native view over the window's area.
fn place(shell: &Shell) {
    let state = &shell.highlights;
    let (window, view) = (state.window.borrow(), state.view.borrow());
    let (Some(window), Some(view)) = (&*window, &*view) else {
        return;
    };
    let (width, height) = (window.get_px_width(), window.get_px_height());
    view.set_rect(window.get_px_x(), window.get_px_y(), width, height);
    view.set_visible(state.attached.get() && width > 0 && height > 0);
    if state.attached.get() && state.size.replace((width, height)) != (width, height) {
        shell.commands.send(Command::ResizeClipView {
            width: width.max(1) as u32,
            height: height.max(1) as u32,
        });
    }
}

/// The core told where the clip in the window is.
pub(crate) fn time(shell: &Shell, time: ClipTime) {
    let state = &shell.highlights;
    let shaped;
    let ends = {
        let mut trim = state.trim.borrow_mut();
        let Some(trim) = &mut *trim else {
            return;
        };
        let before = trim.time;
        trim.time = time;
        shaped = before.size != time.size;
        if before.length == 0 && time.length > 0 {
            trim.part = Part {
                from: 0,
                to: time.length,
            };
        }
        let settles = (trim.jumped).is_some_and(|since| since.elapsed() < SETTLES);
        if settles || state.wanted.get().is_some() {
            trim.time.at = before.at;
        }
        // It stops where the kept part ends, unless it began behind it.
        let to = trim.part.to;
        time.playing && !settles && before.at < to && time.at >= to && to < time.length
    };
    if ends {
        shell.commands.send(Command::RunClip {
            plays: false,
            from: None,
        });
    }
    if shaped {
        show_upright(shell);
    }
    show_trim(shell);
}

fn show_trim(shell: &Shell) {
    let state = &shell.highlights;
    let (window, trim) = (state.window.borrow(), state.trim.borrow());
    let (Some(window), Some(trim)) = (&*window, &*trim) else {
        return;
    };
    let length = trim.time.length;
    let place = |ms: u64| (ms as f32 / length.max(1) as f32).clamp(0.0, 1.0);
    window.set_opened(length > 0);
    window.set_playing(trim.time.playing);
    window.set_at(place(trim.time.at));
    window.set_start(place(trim.part.from));
    window.set_end(place(trim.part.to));
    window.set_time(format!("{} / {}", time_text(trim.time.at), time_text(length)).into());
    let part = trim.part;
    window.set_part(
        tr!(
            "{0} to {1} ({2} s)",
            time_text(part.from),
            time_text(part.to),
            decimal(part.to.saturating_sub(part.from) as f64 / 1000.0, 1)
        )
        .into(),
    );
    window.set_whole(part.is_whole(length));
    window.set_saving(trim.saving);
    window.set_on_stream(state.plays.borrow().as_ref() == Some(&trim.file));
    window.set_upright(is_upright(shell, trim));
    window.set_tall(trim.time.size.0 < trim.time.size.1);
    let exports = state.exports.borrow();
    window.set_exporting(exports.is_some());
    let done = exports.as_ref().map_or(0.0, |(_, done)| *done);
    window.set_progress(format!("{} %", (done * 100.0).round()).into());
}

/// Jumps there. While something is dragged, only every now and then: each
/// jump decodes the video from its last full picture on.
fn seek(shell: &Shell, to: u64) {
    let state = &shell.highlights;
    if let Some(trim) = &mut *state.trim.borrow_mut() {
        trim.time.at = to;
        trim.jumped = Some(Instant::now());
    }
    if state.wanted.replace(Some(to)).is_none() {
        state.seeks.start(slint::TimerMode::SingleShot, SEEKS, || {
            if let Some(shell) = current_shell()
                && let Some(to) = shell.highlights.wanted.take()
            {
                shell.commands.send(Command::SeekClip(to));
            }
        });
    }
    show_trim(shell);
}

/// The window's clip and where it is, if its file is open and not being
/// saved.
fn with_part(shell: &Shell, change: impl FnOnce(&mut Trim) -> Option<u64>) {
    let to = {
        let mut trim = shell.highlights.trim.borrow_mut();
        match &mut *trim {
            Some(trim) if trim.time.length > 0 && !trim.saving => change(trim),
            _ => return,
        }
    };
    if let Some(window) = &*shell.highlights.window.borrow() {
        window.set_note("".into());
    }
    match to {
        Some(to) => seek(shell, to),
        None => show_trim(shell),
    }
}

fn bind_window(window: &TrimWindow) {
    fn ms(at: f32, length: u64) -> u64 {
        (f64::from(at.clamp(0.0, 1.0)) * length as f64).round() as u64
    }
    window.on_geometry_changed(|| defer(place));
    window.on_close_window(|| defer(close));
    window.window().on_close_requested(|| {
        defer(close);
        CloseRequestResponse::HideWindow
    });
    window.on_seek(|at| {
        defer(move |shell| with_part(shell, |trim| Some(ms(at, trim.time.length))));
    });
    window.on_step(|by| {
        defer(move |shell| {
            with_part(shell, |trim| {
                let to = trim.time.at.saturating_add_signed(i64::from(by));
                Some(to.min(trim.time.length))
            });
        });
    });
    // The picture shows where the end being dragged is.
    window.on_move_start(|at| {
        defer(move |shell| {
            with_part(shell, |trim| {
                trim.part = trim.part.begin(ms(at, trim.time.length));
                Some(trim.part.from)
            });
        });
    });
    window.on_move_end(|at| {
        defer(move |shell| {
            with_part(shell, |trim| {
                trim.part = (trim.part).finish(ms(at, trim.time.length), trim.time.length);
                Some(trim.part.to)
            });
        });
    });
    window.on_start_here(|| {
        defer(|shell| {
            with_part(shell, |trim| {
                trim.part = trim.part.begin(trim.time.at);
                None
            });
        });
    });
    window.on_end_here(|| {
        defer(|shell| {
            with_part(shell, |trim| {
                trim.part = trim.part.finish(trim.time.at, trim.time.length);
                None
            });
        });
    });
    window.on_play(|| defer(play));
    window.on_play_stream(|| defer(play_stream));
    window.on_save(|| defer(save));
    window.on_set_upright(|on| {
        defer(move |shell| {
            shell.highlights.upright.set(on);
            note(shell, "", false);
            show_upright(shell);
            show_trim(shell);
        });
    });
    window.on_set_layout(|i| {
        defer(move |shell| {
            let layout = match i {
                1 => UprightLayout::Whole,
                2 => UprightLayout::Camera,
                _ => UprightLayout::Cut,
            };
            change_upright(shell, true, |look, _| UprightLook { layout, ..look });
        });
    });
    window.on_set_game_zoom(|value| {
        defer(move |shell| {
            change_upright(shell, false, |look, video| {
                look.zoomed(video, false, zoom_of(value))
            });
        });
    });
    window.on_set_camera_zoom(|value| {
        defer(move |shell| {
            change_upright(shell, false, |look, video| {
                look.zoomed(video, true, zoom_of(value))
            });
        });
    });
    window.on_set_share(|value| {
        defer(move |shell| {
            let (least, most) = UprightLook::SHARES;
            let share = least + value.clamp(0.0, 1.0) * (most - least);
            change_upright(shell, false, |look, _| UprightLook { share, ..look });
        });
    });
    window.on_set_corner(|right, bottom| {
        defer(move |shell| {
            change_upright(shell, true, |look, _| look.camera_in(right, bottom));
        });
    });
    window.on_grab(|x, y| {
        defer(move |shell| {
            let look = shell.settings.borrow().upright;
            shell.highlights.grabbed.set(Some(Grabbed {
                look,
                camera: look.is_camera(y),
                at: (x, y),
            }));
        });
    });
    window.on_drag(|x, y| {
        defer(move |shell| {
            if let Some(Grabbed { look, camera, at }) = shell.highlights.grabbed.get() {
                change_upright(shell, false, |_, video| {
                    look.dragged(video, camera, (x - at.0, y - at.1))
                });
            }
        });
    });
    window.on_let_go(|| {
        defer(|shell| {
            shell.highlights.grabbed.set(None);
            shell.save_settings();
        });
    });
    window.on_turn_wheel(|_, y, delta| {
        defer(move |shell| {
            change_upright(shell, true, |look, video| {
                let camera = look.is_camera(y);
                let zoom = if camera {
                    look.camera.zoom
                } else {
                    look.game.zoom
                };
                look.zoomed(video, camera, zoom * 1.1_f32.powf(delta / 60.0))
            });
        });
    });
    window.on_export(|| defer(export));
    window.on_cancel_export(|| defer(|shell| shell.commands.send(Command::CancelUpright)));
}

fn play(shell: &Shell) {
    let state = &shell.highlights;
    let (plays, from) = {
        let mut trim = state.trim.borrow_mut();
        let Some(trim) = &mut *trim else {
            return;
        };
        let Part { from, to } = trim.part;
        // At its end, or outside what is kept: from the start again.
        let again = trim.time.at + 100 >= to || trim.time.at < from;
        if !trim.time.playing && again {
            trim.time.at = from;
            trim.jumped = Some(Instant::now());
        }
        (!trim.time.playing, again.then_some(from))
    };
    // A jump that still waits comes with it.
    let from = from.or(state.wanted.take());
    shell.commands.send(Command::RunClip { plays, from });
}

fn play_stream(shell: &Shell) {
    let state = &shell.highlights;
    let clip = {
        let trim = state.trim.borrow();
        let Some(trim) = &*trim else {
            return;
        };
        if state.plays.borrow().as_ref() == Some(&trim.file) {
            None
        } else {
            Some(Clip {
                file: trim.file.clone(),
                part: if trim.part.is_whole(trim.time.length) {
                    ClipPart::All
                } else {
                    ClipPart::Between(trim.part.from, trim.part.to)
                },
            })
        }
    };
    shell
        .commands
        .send(clip.map_or(Command::StopClip, Command::PlayClip));
}

/// Writes the part to a file of its own, away from the UI.
fn save(shell: &Shell) {
    let state = &shell.highlights;
    let (file, part) = {
        let mut trim = state.trim.borrow_mut();
        let Some(trim) = &mut *trim else {
            return;
        };
        if trim.saving || trim.part.is_whole(trim.time.length) {
            return;
        }
        trim.saving = true;
        (trim.file.clone(), trim.part)
    };
    note(shell, "", false);
    show_trim(shell);
    let to = cut_name(&file, part, Path::exists);
    let spawned = std::thread::Builder::new()
        .name("trim clip".into())
        .spawn(move || {
            let time = Duration::from_millis;
            let result = cut_video(&file, &to, time(part.from), time(part.to));
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(shell) = current_shell() {
                    saved(&shell, &file, &to, result);
                }
            });
        });
    if let Err(err) = spawned {
        log::warn!("cannot trim a clip: {err}");
        if let Some(trim) = &mut *state.trim.borrow_mut() {
            trim.saving = false;
        }
        show_trim(shell);
    }
}

fn saved(shell: &Shell, file: &Path, to: &Path, result: Result<Duration, CutError>) {
    let (text, bad) = match &result {
        Ok(earlier) => {
            log::info!("a clip was trimmed");
            let name = to.file_name().unwrap_or_default().to_string_lossy();
            let earlier = earlier.as_secs_f64();
            if earlier < 0.1 {
                (tr!("Saved as “{0}”", name), false)
            } else {
                (
                    tr!(
                        "Saved as “{0}”. It begins {1} s earlier: without a new encoding a video can only begin at a full picture.",
                        name,
                        decimal(earlier, 1)
                    ),
                    false,
                )
            }
        }
        Err(err) => {
            log::warn!("a clip can't be trimmed: {err}");
            // What was begun is of no use.
            let _ = std::fs::remove_file(to);
            (tr!("The clip could not be saved: {0}", err), true)
        }
    };
    // Perhaps another clip is in the window by now, or none.
    let still = match &mut *shell.highlights.trim.borrow_mut() {
        Some(trim) if trim.file == file => {
            trim.saving = false;
            true
        }
        _ => false,
    };
    if still {
        note(shell, &text, bad);
        show_trim(shell);
    } else {
        shell.notice(&text);
    }
    look(shell);
}

// --- Upright videos ------------------------------------------------------------

/// The slider: each step enlarges as much as the last.
fn zoom_of(value: f32) -> f32 {
    UPRIGHT_ZOOM_MAX.powf(value.clamp(0.0, 1.0))
}

fn of_zoom(zoom: f32) -> f32 {
    zoom.clamp(1.0, UPRIGHT_ZOOM_MAX).ln() / UPRIGHT_ZOOM_MAX.ln()
}

/// Whether the window shows its clip as an upright video. One that is
/// upright already stays as it is, as does one that hasn't shown itself yet.
fn is_upright(shell: &Shell, trim: &Trim) -> bool {
    shell.highlights.upright.get() && trim.time.size.0 > trim.time.size.1
}

/// Tells the window and the core how the clip is upright, or that it isn't.
fn show_upright(shell: &Shell) {
    let look = shell.settings.borrow().upright;
    if let Some(window) = &*shell.highlights.window.borrow() {
        window.set_layout(match look.layout {
            UprightLayout::Cut => 0,
            UprightLayout::Whole => 1,
            UprightLayout::Camera => 2,
        });
        let zoom_text = |zoom: f32| format!("{}×", decimal(f64::from(zoom.max(1.0)), 1));
        let (least, most) = UprightLook::SHARES;
        window.set_game_zoom(of_zoom(look.game.zoom));
        window.set_game_zoom_text(zoom_text(look.game.zoom).into());
        window.set_camera_zoom(of_zoom(look.camera.zoom));
        window.set_camera_zoom_text(zoom_text(look.camera.zoom).into());
        window.set_share(((look.share - least) / (most - least)).clamp(0.0, 1.0));
        window.set_share_text(format!("{} %", (look.share * 100.0).round()).into());
    }
    let on = (shell.highlights.trim.borrow().as_ref()).is_some_and(|trim| is_upright(shell, trim));
    (shell.commands).send(Command::ShowUpright(on.then_some(look)));
}

/// Changes the look with the clip's size; `done`: it is also saved.
fn change_upright(
    shell: &Shell,
    done: bool,
    change: impl FnOnce(UprightLook, (u32, u32)) -> UprightLook,
) {
    let size = match &*shell.highlights.trim.borrow() {
        Some(trim) if trim.time.size.0 > 0 => trim.time.size,
        _ => return,
    };
    {
        let mut settings = shell.settings.borrow_mut();
        settings.upright = change(settings.upright, size);
    }
    show_upright(shell);
    if done {
        shell.save_settings();
    }
}

fn export(shell: &Shell) {
    let state = &shell.highlights;
    let (file, part, whole) = {
        let trim = state.trim.borrow();
        let Some(trim) = trim.as_ref().filter(|trim| trim.time.length > 0) else {
            return;
        };
        let whole = trim.part.is_whole(trim.time.length);
        (trim.file.clone(), trim.part, whole)
    };
    if state.exports.borrow().is_some() {
        return;
    }
    note(shell, "", false);
    let target = upright_name(&file, (!whole).then_some(part), Path::exists);
    *state.exports.borrow_mut() = Some((file.clone(), 0.0));
    shell.commands.send(Command::ExportUpright {
        file,
        target,
        from: part.from,
        to: part.to,
        look: shell.settings.borrow().upright,
    });
    show_trim(shell);
}

/// The core told how far an upright video is.
pub(crate) fn exported(shell: &Shell, state: UprightExport) {
    let exports = &shell.highlights.exports;
    let file = exports.borrow().as_ref().map(|(file, _)| file.clone());
    let (text, bad) = match state {
        UprightExport::Runs(done) => {
            if let Some((_, was)) = &mut *exports.borrow_mut() {
                *was = done;
            }
            return show_trim(shell);
        }
        UprightExport::Saved(to) => {
            let name = to.file_name().unwrap_or_default().to_string_lossy();
            (tr!("Saved as “{0}”", name), false)
        }
        UprightExport::Failed(why) => (tr!("The upright video could not be saved: {0}", why), true),
        UprightExport::Cancelled => (tr!("The upright video was not saved.").into(), false),
    };
    exports.borrow_mut().take();
    let still = {
        let trim = shell.highlights.trim.borrow();
        file.is_some() && trim.as_ref().map(|trim| &trim.file) == file.as_ref()
    };
    if still {
        note(shell, &text, bad);
    } else {
        shell.notice(&text);
    }
    show_trim(shell);
    look(shell);
}

fn note(shell: &Shell, text: &str, bad: bool) {
    if let Some(window) = &*shell.highlights.window.borrow() {
        window.set_note(text.into());
        window.set_note_bad(bad);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_dates_and_times() {
        let shown = |name: &str| shown_name(Path::new(name));
        let folder = Path::new("v").join("Replay 2026-12-25 14-03-22.mkv");
        assert_eq!(shown_name(&folder), "2026-12-25 14:03:22");
        assert_eq!(
            shown("Replay 2026-12-25 14-03-22 (0m12s-0m20s).mkv"),
            "2026-12-25 14:03:22 (0m12s-0m20s)"
        );
        assert_eq!(shown("Replay the best one.mp4"), "the best one");
        assert_eq!(shown("Replay größter Fund.mp4"), "größter Fund");
    }

    #[test]
    fn times_are_minutes_and_seconds() {
        assert_eq!(time_text(0), "0:00.0");
        assert_eq!(time_text(65_349), "1:05.3");
        assert_eq!(time_text(600_000), "10:00.0");
        assert_eq!(time_name(65_349), "1m05s");
    }

    #[test]
    fn a_cut_says_what_it_is() {
        let line = |name: &str| {
            let file = SavedReplay {
                file: name.into(),
                bytes: 2_400_000,
                at: std::time::SystemTime::UNIX_EPOCH,
            };
            let row = row(&file, None);
            format!("{} | {}", row.name, row.detail)
        };
        assert_eq!(
            line("Replay 2026-12-25 14-03-22.mkv"),
            "2026-12-25 14:03:22 | 2 MB"
        );
        assert_eq!(
            line("Replay 2026-12-25 14-03-22 (0m12s-0m20s) 2.mkv"),
            "2026-12-25 14:03:22 | 0m12s-0m20s 2 · 2 MB"
        );
        assert_eq!(
            line("Replay 2026-12-25 14-03-22 (0m12s-0m20s) Vertical.mp4"),
            "2026-12-25 14:03:22 | 0m12s-0m20s Vertical · 2 MB"
        );
    }

    #[test]
    fn parts_keep_their_order() {
        let all = Part {
            from: 0,
            to: 30_000,
        };
        assert!(all.is_whole(30_000));
        let part = all.begin(12_000).finish(20_000, 30_000);
        assert_eq!((part.from, part.to), (12_000, 20_000));
        assert!(!part.is_whole(30_000));
        // Neither end passes the other.
        assert_eq!(part.begin(25_000).from, 20_000 - SHORTEST);
        assert_eq!(part.finish(3_000, 30_000).to, 12_000 + SHORTEST);
        assert_eq!(part.finish(90_000, 30_000).to, 30_000);
        // A clip shorter than that stays whole.
        let short = Part { from: 0, to: 300 };
        assert_eq!(short.begin(200), short);
        assert_eq!(short.finish(100, 300), short);
    }

    #[test]
    fn a_new_clip_never_replaces_another() {
        let file = Path::new("D:\\v\\Replay x.mkv");
        let part = Part {
            from: 12_000,
            to: 20_900,
        };
        let first = PathBuf::from("D:\\v\\Replay x (0m12s-0m20s).mkv");
        assert_eq!(cut_name(file, part, |_| false), first);
        assert_eq!(
            cut_name(file, part, |name| name == first),
            PathBuf::from("D:\\v\\Replay x (0m12s-0m20s) 2.mkv")
        );
        assert_eq!(
            upright_name(file, Some(part), |_| false),
            PathBuf::from("D:\\v\\Replay x (0m12s-0m20s) Vertical.mp4")
        );
        let whole = PathBuf::from("D:\\v\\Replay x Vertical.mp4");
        assert_eq!(
            upright_name(file, None, |name| name == whole),
            PathBuf::from("D:\\v\\Replay x Vertical 2.mp4")
        );
    }

    #[test]
    fn the_zoom_slider_covers_everything() {
        assert_eq!((zoom_of(0.0), zoom_of(1.0)), (1.0, UPRIGHT_ZOOM_MAX));
        for zoom in [1.0, 1.7, 3.0, 12.0] {
            assert!((zoom_of(of_zoom(zoom)) - zoom).abs() < 0.001);
        }
        assert_eq!(of_zoom(0.2), 0.0);
    }
}
