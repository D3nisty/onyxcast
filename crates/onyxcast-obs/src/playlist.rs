//! The playlist (`docs/concept.md` §5.44): videos and music from files,
//! folders and addresses, one after another. OBS leaves this to an
//! installed VLC; here each entry is a private `ffmpeg_source` of its own.
//!
//! The settings are named like those of OBS' VLC source, so an imported one
//! goes on working. Which entry is next says `playlist_plan.rs`.

use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use onyxcast_obs_sys as sys;

use crate::move_transition::{SourceRef, cstring};
use crate::playlist_plan::{MEDIA_EXTENSIONS, Order, is_address, playable};
use crate::{Context, Data};

/// The playlist's type id.
pub const PLAYLIST_SOURCE: &str = "onyxcast_playlist";

const LIST: &CStr = c"playlist";
const LOOP: &CStr = c"loop";
const SHUFFLE: &CStr = c"shuffle";
const BEHAVIOR: &CStr = c"playback_behavior";

const STOP_RESTART: &CStr = c"stop_restart";
const PAUSE_UNPAUSE: &CStr = c"pause_unpause";
const ALWAYS_PLAY: &CStr = c"always_play";

/// How long an entry may take to start before the next one gets its turn.
const FILE_PATIENCE: Duration = Duration::from_secs(5);
const ADDRESS_PATIENCE: Duration = Duration::from_secs(20);
/// How long the last picture stays while the next entry has none yet.
const PICTURE_PATIENCE: Duration = Duration::from_millis(500);

/// The playlist's texts, in the UI's language.
#[derive(Debug, Clone, Copy)]
pub struct PlaylistTexts<'a> {
    /// The type's name.
    pub name: &'a str,
    pub list: &'a str,
    /// What the file dialog calls the files.
    pub files_filter: &'a str,
    /// Shown while nothing of the list is there, and when nothing of it
    /// could be played.
    pub missing: &'a str,
    pub broken: &'a str,
    pub again: &'a str,
    pub shuffle: &'a str,
    pub behavior: &'a str,
    pub pause_unpause: &'a str,
    pub stop_restart: &'a str,
    pub always_play: &'a str,
}

struct Texts {
    name: CString,
    list: CString,
    filter: CString,
    missing: CString,
    broken: CString,
    again: CString,
    shuffle: CString,
    behavior: CString,
    pause_unpause: CString,
    stop_restart: CString,
    always_play: CString,
}

/// The texts in use, never freed (see the Move transition's).
static TEXTS: AtomicPtr<Texts> = AtomicPtr::new(std::ptr::null_mut());

fn texts() -> Option<&'static Texts> {
    // SAFETY: null or a leaked box from `set_texts`, never changed or freed.
    unsafe { TEXTS.load(Ordering::Acquire).as_ref() }
}

fn set_texts(t: &PlaylistTexts<'_>) {
    let texts = Box::leak(Box::new(Texts {
        name: cstring(t.name),
        list: cstring(t.list),
        filter: crate::image_transition::file_filter(t.files_filter, MEDIA_EXTENSIONS),
        missing: cstring(t.missing),
        broken: cstring(t.broken),
        again: cstring(t.again),
        shuffle: cstring(t.shuffle),
        behavior: cstring(t.behavior),
        pause_unpause: cstring(t.pause_unpause),
        stop_restart: cstring(t.stop_restart),
        always_play: cstring(t.always_play),
    }));
    TEXTS.store(texts, Ordering::Release);
}

impl Context {
    /// Registers the playlist. Do it before a collection is loaded.
    pub fn register_playlist(&self, texts: &PlaylistTexts<'_>) {
        set_texts(texts);
        // libobs is running while `self` lives.
        register();
    }

    /// Changes the playlist's texts, after the UI's language did.
    pub fn set_playlist_texts(&self, texts: &PlaylistTexts<'_>) {
        set_texts(texts);
    }
}

fn register() {
    // libobs keeps a pointer to the id: it lives as long as the program.
    let id = Box::leak(cstring(PLAYLIST_SOURCE).into_boxed_c_str());
    let info = sys::obs_source_info {
        id: id.as_ptr(),
        type_: sys::OBS_SOURCE_TYPE_INPUT,
        output_flags: sys::OBS_SOURCE_VIDEO
            | sys::OBS_SOURCE_AUDIO
            | sys::OBS_SOURCE_CUSTOM_DRAW
            | sys::OBS_SOURCE_DO_NOT_DUPLICATE
            | sys::OBS_SOURCE_CONTROLLABLE_MEDIA,
        icon_type: sys::OBS_ICON_TYPE_MEDIA,
        get_name: Some(get_name),
        create: Some(create),
        destroy: Some(destroy),
        get_properties: Some(get_properties),
        get_defaults: Some(get_defaults),
        update: Some(update),
        get_width: Some(get_width),
        get_height: Some(get_height),
        video_tick: Some(video_tick),
        video_render: Some(video_render),
        video_get_color_space: Some(color_space),
        media_play_pause: Some(media_play_pause),
        media_restart: Some(media_restart),
        media_stop: Some(media_stop),
        media_next: Some(media_next),
        media_previous: Some(media_previous),
        media_get_duration: Some(media_get_duration),
        media_get_time: Some(media_get_time),
        media_set_time: Some(media_set_time),
        media_get_state: Some(media_get_state),
        ..Default::default()
    };
    // SAFETY: libobs is running (the caller's contract); info is valid for
    // the call and libobs copies it; the id is leaked.
    unsafe { sys::obs_register_source_s(&info, std::mem::size_of::<sys::obs_source_info>()) };
}

/// One playlist (`data` in the callbacks), used shared: libobs plays it on
/// the graphics thread, but asks what it does from any.
struct Instance {
    /// The playlist source itself. Not a reference: it owns this instance
    /// and outlives it.
    source: *mut sys::obs_source_t,
    /// Only locked for a moment. Never while a source is made or released,
    /// as libobs may wait for another thread then that waits for this.
    state: Mutex<State>,
    /// The picture's width and height, as of the last frame. libobs asks
    /// with the playlist's filters locked. Asking the entry then, which locks
    /// its own, would wait for good for the thread that holds those and
    /// brings the playlist its sound (`hear`). For the same reason these
    /// two aren't behind `state`, which is held while entries are asked.
    size: [AtomicU32; 2],
}

/// What it does while no scene on the program shows it.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Behavior {
    /// Starts over when it is shown again.
    Restart,
    /// Goes on where it was.
    #[default]
    Pause,
    /// Plays all the time.
    Always,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Phase {
    /// Nothing has played yet.
    #[default]
    Idle,
    Playing,
    /// By the user.
    Paused,
    Stopped,
    Ended,
}

/// Where a thread puts the files behind the entries, once it knows them.
type Found = Arc<Mutex<Option<Vec<String>>>>;

#[derive(Default)]
struct State {
    /// The list as it is set.
    entries: Vec<String>,
    /// What there is to play of it.
    files: Vec<String>,
    /// A look at the disk is going on.
    looking: Option<Found>,
    order: Order,
    again: bool,
    shuffle: bool,
    behavior: Behavior,
    phase: Phase,
    /// A scene on the program shows it.
    active: bool,
    /// Paused only because none does.
    resting: bool,
    track: Option<Track>,
    /// The entry before, whose last picture stays a moment.
    before: Option<Track>,
    /// Entries in a row that didn't play.
    failed: usize,
    /// None of them did.
    broken: bool,
    /// libobs was told that it plays.
    told: bool,
    /// What has to be done with the tracks at the next frame.
    wanted: Option<Wanted>,
}

/// Why nothing plays.
#[derive(Clone, Copy)]
enum Problem {
    Missing,
    Broken,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wanted {
    /// Play the entry the order is at, from its start.
    Start,
    /// Play nothing.
    Nothing,
}

/// An entry that is playing.
struct Track {
    media: SourceRef,
    /// The playlist, which its sound goes to while it is heard.
    heard_by: Option<*mut sys::obs_source_t>,
    address: bool,
    began: Instant,
    /// It really plays.
    seen: bool,
}

impl Track {
    fn new(file: &str, playlist: *mut sys::obs_source_t) -> Option<Self> {
        let address = is_address(file);
        let settings = Data::new()
            .set_bool("is_local_file", !address)
            .set_string(if address { "input" } else { "local_file" }, file)
            .set_bool("looping", false)
            // Plays from now on, wherever the playlist is shown.
            .set_bool("restart_on_activate", false)
            .set_bool("clear_on_media_end", false)
            .set_bool("log_changes", false);
        // SAFETY: libobs runs while a playlist lives; strings and settings
        // are valid for the call, which returns a new reference or null.
        let media = SourceRef::take(unsafe {
            sys::obs_source_create_private(
                c"ffmpeg_source".as_ptr(),
                c"Playlist entry".as_ptr(),
                settings.as_ptr(),
            )
        })?;
        // SAFETY: the entry is live. The playlist outlives the callback:
        // `mute` takes it off before the entry goes, and all entries go
        // before the playlist does.
        unsafe {
            sys::obs_source_add_audio_capture_callback(media.0, Some(hear), playlist.cast());
        }
        Some(Self {
            media,
            heard_by: Some(playlist),
            address,
            began: Instant::now(),
            seen: false,
        })
    }

    /// Its sound doesn't reach the playlist any more.
    fn mute(&mut self) {
        if let Some(playlist) = self.heard_by.take() {
            // SAFETY: the same callback and parameter as in `new`. libobs
            // waits for one that is running.
            unsafe {
                sys::obs_source_remove_audio_capture_callback(
                    self.media.0,
                    Some(hear),
                    playlist.cast(),
                );
            }
        }
    }

    fn has_picture(&self) -> bool {
        size_of(self.media.0).is_some()
    }

    fn media_state(&self) -> sys::obs_media_state {
        // SAFETY: the entry is live.
        unsafe { sys::obs_source_media_get_state(self.media.0) }
    }

    fn pause(&self, pause: bool) {
        // SAFETY: the entry is live; libobs queues this for its next frame.
        unsafe { sys::obs_source_media_play_pause(self.media.0, pause) };
    }

    fn overdue(&self) -> bool {
        let patience = if self.address {
            ADDRESS_PATIENCE
        } else {
            FILE_PATIENCE
        };
        self.began.elapsed() > patience
    }
}

impl Drop for Track {
    fn drop(&mut self) {
        self.mute();
    }
}

fn size_of(source: *mut sys::obs_source_t) -> Option<(u32, u32)> {
    // SAFETY: the caller's source is live.
    let size = unsafe {
        (
            sys::obs_source_get_width(source),
            sys::obs_source_get_height(source),
        )
    };
    (size.0 > 0 && size.1 > 0).then_some(size)
}

/// Passes an entry's sound on to the playlist (`param`).
unsafe extern "C" fn hear(
    param: *mut c_void,
    _entry: *mut sys::obs_source_t,
    audio: *const sys::audio_data,
    _muted: bool,
) {
    let mut format = sys::obs_audio_info {
        samples_per_sec: 0,
        speakers: 0,
    };
    // SAFETY: libobs calls with a live block of sound in its own format;
    // the playlist is live as long as the callback is set (see `Track`).
    unsafe {
        if !sys::obs_get_audio_info(&mut format) {
            return;
        }
        let audio = &*audio;
        let sound = sys::obs_source_audio {
            data: audio.data.map(<*mut u8>::cast_const),
            frames: audio.frames,
            speakers: format.speakers,
            format: sys::AUDIO_FORMAT_FLOAT_PLANAR,
            samples_per_sec: format.samples_per_sec,
            timestamp: audio.timestamp,
        };
        sys::obs_source_output_audio(param.cast(), &sound);
    }
}

/// The texts of the list `key` in the settings.
///
/// # Safety
/// `settings` must be live.
unsafe fn entries(settings: *mut sys::obs_data_t, key: &CStr) -> Vec<String> {
    // SAFETY: per the contract.
    let items = unsafe { crate::properties::list_items(settings, key) };
    (items.into_iter())
        .map(|(value, _)| value)
        .filter(|value| !value.trim().is_empty())
        .collect()
}

/// Something to start the random order with.
fn seed() -> u64 {
    // SAFETY: reads a clock.
    unsafe { sys::os_gettime_ns() }
}

impl State {
    /// Looks up what is behind the entries, on a thread of its own: a
    /// folder on the network may take its time.
    fn look(&mut self) {
        let found = Found::default();
        self.looking = Some(found.clone());
        let entries = self.entries.clone();
        let spawned = std::thread::Builder::new()
            .name("playlist".into())
            .spawn(move || {
                let files = playable(&entries);
                *found.lock().unwrap_or_else(|e| e.into_inner()) = Some(files);
            });
        if let Err(err) = spawned {
            log::warn!("cannot look up the playlist's files: {err}");
            self.looking = None;
        }
    }

    /// Takes over what a look found. What plays goes on if it is still in
    /// the list.
    fn found(&mut self) {
        let files = (self.looking.as_ref())
            .and_then(|found| found.lock().unwrap_or_else(|e| e.into_inner()).take());
        let Some(files) = files else {
            return;
        };
        self.looking = None;
        if files == self.files {
            return;
        }
        let at = self.order.now();
        let playing = at.and_then(|at| self.files.get(at)).cloned();
        let kept = playing.and_then(|file| files.iter().position(|f| *f == file));
        let next = at.map(|at| at.min(files.len().saturating_sub(1)));
        self.files = files;
        self.failed = 0;
        self.broken = false;
        self.order = Order::new(self.files.len(), self.shuffle, seed(), kept.or(next));
        if self.files.is_empty() {
            self.phase = Phase::Idle;
            self.wanted = Some(Wanted::Nothing);
        } else if kept.is_none() && matches!(self.phase, Phase::Playing | Phase::Paused) {
            self.start();
        }
    }

    fn start(&mut self) {
        if self.files.is_empty() {
            return;
        }
        self.phase = Phase::Playing;
        self.resting = false;
        self.wanted = Some(Wanted::Start);
    }

    fn stop(&mut self, phase: Phase) {
        self.phase = phase;
        self.resting = false;
        self.wanted = Some(Wanted::Nothing);
    }

    /// From the first entry again.
    fn restart(&mut self) {
        self.failed = 0;
        self.broken = false;
        self.order.restart();
        self.start();
    }

    /// The scenes that show it came on the program, or went.
    fn shown(&mut self, active: bool) {
        if active == self.active {
            return;
        }
        self.active = active;
        if active {
            // A folder may have more files by now.
            self.look();
        }
        match (self.behavior, active) {
            (Behavior::Restart, true) => self.restart(),
            (Behavior::Restart, false) => {
                if self.phase != Phase::Idle {
                    self.stop(Phase::Stopped);
                }
            }
            (Behavior::Pause, true) => self.rest(false),
            (Behavior::Pause, false) => self.rest(true),
            (Behavior::Always, _) => {}
        }
    }

    fn rest(&mut self, rest: bool) {
        if self.phase != Phase::Playing || rest == self.resting {
            return;
        }
        self.resting = rest;
        if let Some(track) = &mut self.track {
            track.pause(rest);
            // Its time to start begins anew.
            track.began = Instant::now();
        }
    }

    /// Looks at the entry that plays and goes on after it. Returns whether
    /// the list came to its end.
    fn watch(&mut self) -> bool {
        if self.phase != Phase::Playing || self.wanted.is_some() || self.resting {
            return false;
        }
        let over = match &mut self.track {
            None => true,
            Some(track) => match track.media_state() {
                sys::OBS_MEDIA_STATE_PLAYING => {
                    track.seen = true;
                    self.failed = 0;
                    false
                }
                sys::OBS_MEDIA_STATE_ENDED | sys::OBS_MEDIA_STATE_ERROR => true,
                _ => !track.seen && track.overdue(),
            },
        };
        if !over {
            return false;
        }
        if !self.track.as_ref().is_some_and(|t| t.seen) {
            self.failed += 1;
        }
        let broken = self.failed >= self.files.len();
        if !broken && self.order.next(self.again).is_some() {
            self.start();
            return false;
        }
        if broken {
            log::warn!("playlist: none of the {} files plays", self.files.len());
        }
        self.broken = broken;
        self.stop(Phase::Ended);
        true
    }

    fn problem(&self) -> Option<Problem> {
        if self.entries.is_empty() || self.looking.is_some() {
            None
        } else if self.files.is_empty() {
            Some(Problem::Missing)
        } else {
            self.broken.then_some(Problem::Broken)
        }
    }

    /// The entry whose picture is shown.
    fn picture(&self) -> Option<&Track> {
        [&self.track, &self.before]
            .into_iter()
            .flatten()
            .find(|t| t.has_picture())
    }
}

/// A reference of its own to an entry.
fn reference(track: Option<&Track>) -> Option<SourceRef> {
    let raw = track?.media.0;
    // SAFETY: the track holds a reference, so the source is live; the
    // result is a new reference or null.
    SourceRef::take(unsafe { sys::obs_source_get_ref(raw) })
}

impl Instance {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes the settings over.
    ///
    /// # Safety
    /// `settings` must be live.
    unsafe fn apply(&self, settings: *mut sys::obs_data_t) {
        // SAFETY: per the contract; the text is copied before it can change.
        let (entries, again, shuffle, behavior) = unsafe {
            let behavior = sys::obs_data_get_string(settings, BEHAVIOR.as_ptr());
            let behavior = if behavior.is_null() {
                c""
            } else {
                CStr::from_ptr(behavior)
            };
            (
                entries(settings, LIST),
                sys::obs_data_get_bool(settings, LOOP.as_ptr()),
                sys::obs_data_get_bool(settings, SHUFFLE.as_ptr()),
                if behavior == STOP_RESTART {
                    Behavior::Restart
                } else if behavior == ALWAYS_PLAY {
                    Behavior::Always
                } else {
                    Behavior::Pause
                },
            )
        };
        let mut state = self.state();
        state.again = again;
        if state.shuffle != shuffle {
            state.shuffle = shuffle;
            state.order = Order::new(state.files.len(), shuffle, seed(), state.order.now());
        }
        if state.behavior != behavior {
            state.behavior = behavior;
            // It goes on with what it does now, unless it only rests.
            if behavior == Behavior::Always {
                state.rest(false);
            } else if !state.active {
                state.rest(true);
            }
        }
        if state.entries != entries {
            state.entries = entries;
            state.look();
        }
    }
}

unsafe extern "C" fn get_name(_type_data: *mut c_void) -> *const c_char {
    texts().map_or(c"Playlist".as_ptr(), |t| t.name.as_ptr())
}

unsafe extern "C" fn get_defaults(settings: *mut sys::obs_data_t) {
    // SAFETY: settings is live for the call; libobs copies the strings.
    unsafe {
        sys::obs_data_set_default_bool(settings, LOOP.as_ptr(), true);
        sys::obs_data_set_default_bool(settings, SHUFFLE.as_ptr(), false);
        sys::obs_data_set_default_string(settings, BEHAVIOR.as_ptr(), PAUSE_UNPAUSE.as_ptr());
    }
}

unsafe extern "C" fn get_properties(data: *mut c_void) -> *mut sys::obs_properties_t {
    // SAFETY: a new properties object, which libobs takes over.
    let props = unsafe { sys::obs_properties_create() };
    let Some(texts) = texts() else {
        return props;
    };
    // Null when libobs asks for the type's properties without a source.
    // SAFETY: else data is our Instance, used shared.
    let problem = unsafe { data.cast::<Instance>().as_ref() }
        .and_then(|i| i.state().problem())
        .map(|problem| match problem {
            Problem::Missing => &texts.missing,
            Problem::Broken => &texts.broken,
        });
    // SAFETY: props is live and ours until returned; all strings are valid
    // for the calls and libobs copies them.
    unsafe {
        sys::obs_properties_add_editable_list(
            props,
            LIST.as_ptr(),
            texts.list.as_ptr(),
            sys::OBS_EDITABLE_LIST_TYPE_FILES_AND_URLS,
            texts.filter.as_ptr(),
            std::ptr::null(),
        );
        if let Some(problem) = problem {
            sys::obs_properties_add_text(
                props,
                c"problem".as_ptr(),
                problem.as_ptr(),
                sys::OBS_TEXT_INFO,
            );
        }
        sys::obs_properties_add_bool(props, LOOP.as_ptr(), texts.again.as_ptr());
        sys::obs_properties_add_bool(props, SHUFFLE.as_ptr(), texts.shuffle.as_ptr());
        let list = sys::obs_properties_add_list(
            props,
            BEHAVIOR.as_ptr(),
            texts.behavior.as_ptr(),
            sys::OBS_COMBO_TYPE_LIST,
            sys::OBS_COMBO_FORMAT_STRING,
        );
        for (key, label) in [
            (PAUSE_UNPAUSE, &texts.pause_unpause),
            (STOP_RESTART, &texts.stop_restart),
            (ALWAYS_PLAY, &texts.always_play),
        ] {
            sys::obs_property_list_add_string(list, label.as_ptr(), key.as_ptr());
        }
    }
    props
}

unsafe extern "C" fn create(
    settings: *mut sys::obs_data_t,
    source: *mut sys::obs_source_t,
) -> *mut c_void {
    let instance = Box::new(Instance {
        source,
        state: Mutex::default(),
        size: Default::default(),
    });
    // SAFETY: settings is live for the call.
    unsafe { instance.apply(settings) };
    Box::into_raw(instance).cast()
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    // SAFETY: made by Box::into_raw in `create`; libobs destroys it once,
    // after the last callback. The tracks go with it, and their sound first.
    drop(unsafe { Box::from_raw(data.cast::<Instance>()) });
}

unsafe extern "C" fn update(data: *mut c_void, settings: *mut sys::obs_data_t) {
    // SAFETY: data is our Instance, used shared; settings is live.
    unsafe { (*data.cast::<Instance>()).apply(settings) };
}

unsafe extern "C" fn video_tick(data: *mut c_void, _seconds: f32) {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    // SAFETY: the playlist is live.
    let active = unsafe { sys::obs_source_active(instance.source) };
    let (wanted, file, ended, started) = {
        let mut state = instance.state();
        state.found();
        state.shown(active);
        // The first time there is something to play.
        if state.phase == Phase::Idle && (state.active || state.behavior == Behavior::Always) {
            state.start();
        }
        let ended = state.watch();
        let plays = matches!(state.phase, Phase::Playing | Phase::Paused);
        let started = plays && !state.told;
        state.told = plays;
        let wanted = state.wanted.take();
        let file = (state.order.now()).and_then(|at| state.files.get(at).cloned());
        (wanted, file, ended, started)
    };

    // Made and released without the lock (see `Instance::state`). Only this
    // thread changes the tracks.
    if let Some(wanted) = wanted {
        let new = (file.filter(|_| wanted == Wanted::Start))
            .and_then(|file| Track::new(&file, instance.source));
        let old = {
            let mut state = instance.state();
            [
                std::mem::replace(&mut state.track, new),
                state.before.take(),
            ]
        };
        if wanted == Wanted::Start {
            // The last picture stays, silently, until there is a new one.
            let last = old.into_iter().flatten().find(Track::has_picture);
            if let Some(mut last) = last {
                last.mute();
                instance.state().before = Some(last);
            }
        }
    }
    let gone = {
        let mut state = instance.state();
        let waits = (state.track.as_ref())
            .is_some_and(|t| !t.has_picture() && t.began.elapsed() < PICTURE_PATIENCE);
        if waits { None } else { state.before.take() }
    };
    drop(gone);
    let picture = reference(instance.state().picture());
    let (width, height) = picture.and_then(|p| size_of(p.0)).unwrap_or_default();
    instance.size[0].store(width, Ordering::Relaxed);
    instance.size[1].store(height, Ordering::Relaxed);
    // SAFETY: the playlist is live.
    unsafe {
        if started {
            sys::obs_source_media_started(instance.source);
        }
        if ended {
            sys::obs_source_media_ended(instance.source);
        }
    }
}

/// The picture shown now.
///
/// # Safety
/// `data` must be an [`Instance`].
unsafe fn picture(data: *mut c_void) -> Option<SourceRef> {
    // SAFETY: per the contract, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    reference(instance.state().picture())
}

unsafe extern "C" fn get_width(data: *mut c_void) -> u32 {
    // SAFETY: data is our Instance, used shared.
    unsafe { &*data.cast::<Instance>() }.size[0].load(Ordering::Relaxed)
}

unsafe extern "C" fn get_height(data: *mut c_void) -> u32 {
    // SAFETY: data is our Instance, used shared.
    unsafe { &*data.cast::<Instance>() }.size[1].load(Ordering::Relaxed)
}

unsafe extern "C" fn video_render(data: *mut c_void, _effect: *mut sys::gs_effect_t) {
    // SAFETY: data is our Instance; libobs calls inside the graphics
    // context, and the picture is live while it is drawn.
    unsafe {
        if let Some(picture) = picture(data) {
            sys::obs_source_video_render(picture.0);
        }
    }
}

unsafe extern "C" fn color_space(
    data: *mut c_void,
    count: usize,
    preferred: *const sys::gs_color_space,
) -> sys::gs_color_space {
    // SAFETY: data is our Instance; the rest is passed on as libobs gave it.
    unsafe {
        picture(data).map_or(sys::GS_CS_SRGB, |p| {
            sys::obs_source_get_color_space(p.0, count, preferred)
        })
    }
}

// --- Controls. libobs queues them for the playlist's next frame. ------------

unsafe extern "C" fn media_play_pause(data: *mut c_void, pause: bool) {
    // SAFETY: data is our Instance, used shared.
    let mut state = unsafe { &*data.cast::<Instance>() }.state();
    match (state.phase, pause) {
        (Phase::Playing, true) => {
            state.phase = Phase::Paused;
            state.resting = false;
            if let Some(track) = &state.track {
                track.pause(true);
            }
        }
        (Phase::Paused, false) => {
            state.phase = Phase::Playing;
            if let Some(track) = &mut state.track {
                track.pause(false);
                track.began = Instant::now();
            }
        }
        (Phase::Idle | Phase::Stopped | Phase::Ended, false) => state.restart(),
        // Resting: wanted all the same.
        (Phase::Playing, false) => state.rest(false),
        _ => {}
    }
}

unsafe extern "C" fn media_restart(data: *mut c_void) {
    // SAFETY: data is our Instance, used shared.
    unsafe { &*data.cast::<Instance>() }.state().restart();
}

unsafe extern "C" fn media_stop(data: *mut c_void) {
    // SAFETY: data is our Instance, used shared.
    let mut state = unsafe { &*data.cast::<Instance>() }.state();
    if state.phase != Phase::Idle {
        state.stop(Phase::Stopped);
    }
}

/// Skips to another entry; past the last one it goes round either way, as
/// the user asked for one.
///
/// # Safety
/// `data` must be an [`Instance`].
unsafe fn skip(data: *mut c_void, to: fn(&mut Order, bool) -> Option<usize>) {
    // SAFETY: per the contract, used shared.
    let mut state = unsafe { &*data.cast::<Instance>() }.state();
    state.failed = 0;
    state.broken = false;
    if to(&mut state.order, true).is_some() {
        state.start();
    }
}

unsafe extern "C" fn media_next(data: *mut c_void) {
    // SAFETY: data is our Instance.
    unsafe { skip(data, Order::next) };
}

unsafe extern "C" fn media_previous(data: *mut c_void) {
    // SAFETY: data is our Instance.
    unsafe { skip(data, Order::previous) };
}

/// What plays now.
///
/// # Safety
/// `data` must be an [`Instance`].
unsafe fn playing(data: *mut c_void) -> Option<SourceRef> {
    // SAFETY: per the contract, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    reference(instance.state().track.as_ref())
}

unsafe extern "C" fn media_get_duration(data: *mut c_void) -> i64 {
    // SAFETY: data is our Instance; the entry is live.
    unsafe { playing(data).map_or(0, |p| sys::obs_source_media_get_duration(p.0)) }
}

unsafe extern "C" fn media_get_time(data: *mut c_void) -> i64 {
    // SAFETY: data is our Instance; the entry is live.
    unsafe { playing(data).map_or(0, |p| sys::obs_source_media_get_time(p.0)) }
}

unsafe extern "C" fn media_set_time(data: *mut c_void, ms: i64) {
    // SAFETY: data is our Instance; the entry is live.
    unsafe {
        if let Some(playing) = playing(data) {
            sys::obs_source_media_set_time(playing.0, ms);
        }
    }
}

unsafe extern "C" fn media_get_state(data: *mut c_void) -> sys::obs_media_state {
    // SAFETY: data is our Instance, used shared.
    let state = unsafe { &*data.cast::<Instance>() }.state();
    if state.problem().is_some() {
        return sys::OBS_MEDIA_STATE_ERROR;
    }
    match state.phase {
        Phase::Idle => sys::OBS_MEDIA_STATE_NONE,
        Phase::Playing if state.resting => sys::OBS_MEDIA_STATE_PAUSED,
        // Also from one entry to the next.
        Phase::Playing => sys::OBS_MEDIA_STATE_PLAYING,
        Phase::Paused => sys::OBS_MEDIA_STATE_PAUSED,
        Phase::Stopped => sys::OBS_MEDIA_STATE_STOPPED,
        Phase::Ended => sys::OBS_MEDIA_STATE_ENDED,
    }
}
