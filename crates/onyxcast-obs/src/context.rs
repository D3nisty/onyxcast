//! The libobs core: startup, shutdown, video/audio setup and object factories.

use std::ffi::{CStr, CString, c_char};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};

use onyxcast_obs_sys as sys;

use crate::data::{Data, cstring};
use crate::display::{Display, NativeWindow, display_color};
use crate::modules::{self, ModuleReport};
use crate::objects::{AsSource, Encoder, Output, Scene, Service, Source};
use crate::{Error, RuntimePaths, logging};

// ---------------------------------------------------------------------------
// Generation guard
//
// Every handle remembers the generation of the core it was created in. It is
// only released into libobs while that same core is still running; after
// obs_shutdown a late release becomes a (logged) leak instead of a
// use-after-free. Releases hold the read lock, shutdown holds the write lock,
// so a release can never overlap obs_shutdown.
// ---------------------------------------------------------------------------

/// 0 = libobs is not running, otherwise the running core's generation.
static GENERATION: RwLock<u64> = RwLock::new(0);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

pub(crate) fn current_generation() -> u64 {
    *GENERATION.read().unwrap_or_else(|e| e.into_inner())
}

/// Runs `release` only while the core of `generation` is still running.
pub(crate) fn release_if_alive(generation: u64, what: &str, release: impl FnOnce()) {
    let current = GENERATION.read().unwrap_or_else(|e| e.into_inner());
    if generation != 0 && *current == generation {
        release();
    } else {
        log::warn!("{what} dropped after libobs shut down; its memory is leaked");
    }
}

// ---------------------------------------------------------------------------

/// Options for [`Context::startup`].
#[derive(Debug, Clone)]
pub struct StartupOptions {
    /// Locale for plugin texts, e.g. `"en-US"`.
    pub locale: String,
    /// Where plugins store their config and caches (rtmp-services downloads
    /// its service list there, win-capture its compatibility data).
    /// Default: `%TEMP%\onyxcast-plugin-config`; apps should pass their own.
    /// `None` does not disable it: plugins then write into folders relative
    /// to the current directory.
    pub module_config_dir: Option<PathBuf>,
    pub runtime: RuntimePaths,
    /// Make the runtime's `bin/64bit` folder the current directory, as OBS
    /// does. Some plugins resolve files relative to it (game capture finds
    /// its hook DLLs at `..\..\core\win-capture\data`). Default: true.
    /// Resolve your own relative paths before starting libobs.
    pub set_working_dir: bool,
}

impl StartupOptions {
    pub fn new(runtime: RuntimePaths) -> Self {
        Self {
            locale: "en-US".into(),
            module_config_dir: Some(std::env::temp_dir().join("onyxcast-plugin-config")),
            runtime,
            set_working_dir: true,
        }
    }
}

/// Video pipeline settings for [`Context::reset_video`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoSettings {
    pub base_width: u32,
    pub base_height: u32,
    pub output_width: u32,
    pub output_height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    /// Index of the GPU to render on.
    pub adapter: u32,
}

impl Default for VideoSettings {
    /// 1920×1080 at 60 fps on the first GPU.
    fn default() -> Self {
        Self {
            base_width: 1920,
            base_height: 1080,
            output_width: 1920,
            output_height: 1080,
            fps_num: 60,
            fps_den: 1,
            adapter: 0,
        }
    }
}

/// Audio pipeline settings for [`Context::reset_audio`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioSettings {
    pub sample_rate: u32,
}

impl Default for AudioSettings {
    /// 48 kHz stereo.
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
        }
    }
}

/// How the render loop is doing, from [`Context::render_stats`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RenderStats {
    /// Frames rendered per second right now.
    pub active_fps: f64,
    /// Average time to render a frame, in nanoseconds.
    pub average_frame_time_ns: u64,
    /// Frames rendered since startup.
    pub total_frames: u32,
    /// Frames skipped because rendering took too long (since startup).
    pub lagged_frames: u32,
}

/// The running libobs core. Shuts libobs down when dropped.
///
/// libobs has one core per process and expects to be shut down on the thread
/// that started it, so a `Context` is neither `Send` nor `Sync`, and only one
/// can exist at a time.
pub struct Context {
    _not_send: PhantomData<*const ()>,
}

/// libobs data folders registered with `obs_add_data_path`, and how many
/// libobs allocations that registration holds.
///
/// libobs keeps these paths in a static list that deliberately survives
/// obs_shutdown, and removing a path keeps the list's buffer. So each path is
/// registered once per process and kept, and its allocations are excluded
/// from [`outstanding_allocations`](crate::outstanding_allocations).
static DATA_PATHS: Mutex<(Vec<CString>, i64)> = Mutex::new((Vec::new(), 0));

#[allow(clippy::useless_conversion, reason = "a C long is shorter on Windows")]
fn register_data_path(path: CString) {
    let mut paths = DATA_PATHS.lock().unwrap_or_else(|e| e.into_inner());
    if paths.0.contains(&path) {
        return;
    }
    // SAFETY: the string is valid for the call and copied by libobs. libobs is
    // not running (the caller holds the generation write lock), so nothing
    // else allocates between the two counter reads.
    let held = unsafe {
        let before = sys::bnum_allocs();
        sys::obs_add_data_path(path.as_ptr());
        sys::bnum_allocs() - before
    };
    paths.1 += i64::from(held);
    paths.0.push(path);
}

/// Allocations that libobs keeps on purpose for the life of the process.
pub(crate) fn persistent_allocations() -> i64 {
    DATA_PATHS.lock().unwrap_or_else(|e| e.into_inner()).1
}

impl Context {
    /// Starts libobs with default options and the development runtime.
    pub fn startup_default() -> Result<Self, Error> {
        Self::startup(StartupOptions::new(RuntimePaths::detect()))
    }

    /// Starts libobs.
    pub fn startup(options: StartupOptions) -> Result<Self, Error> {
        let locale = CString::new(options.locale).map_err(|_| Error::InteriorNul)?;
        if let Some(dir) = &options.module_config_dir {
            // Plugins expect it to exist (rtmp-services caches into it).
            if let Err(err) = std::fs::create_dir_all(dir) {
                log::warn!("cannot create {}: {err}", dir.display());
            }
        }
        let config = options
            .module_config_dir
            .as_deref()
            .map(path_cstring)
            .transpose()?;
        // check_path() in libobs concatenates directory and file name.
        let mut data_path = path_cstring(&options.runtime.libobs_data_dir)?.into_bytes();
        data_path.push(b'/');
        let data_path = CString::new(data_path).map_err(|_| Error::InteriorNul)?;

        let mut generation = GENERATION.write().unwrap_or_else(|e| e.into_inner());
        if *generation != 0 {
            return Err(Error::AlreadyStarted);
        }

        logging::install();
        add_dll_directory(&options.runtime.bin_dir);
        if options.set_working_dir {
            match std::env::set_current_dir(&options.runtime.bin_dir) {
                Ok(()) => log::debug!("working directory: {}", options.runtime.bin_dir.display()),
                Err(err) => log::warn!(
                    "cannot change to {}: {err}; game capture may not find its hooks",
                    options.runtime.bin_dir.display()
                ),
            }
        }
        register_data_path(data_path);

        // SAFETY: all strings are valid for the call and copied by libobs.
        // A null profiler store is allowed. The write lock guarantees libobs
        // is not running and no other thread is starting it.
        let ok = unsafe {
            sys::obs_startup(
                locale.as_ptr(),
                config.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
                ptr::null_mut(),
            )
        };
        if !ok {
            return Err(Error::StartupFailed);
        }
        *generation = NEXT_GENERATION.fetch_add(1, Ordering::SeqCst);

        Ok(Self {
            _not_send: PhantomData,
        })
    }

    /// Changes the locale plugins show their texts in (property names,
    /// list items), e.g. `"de-DE"`. Texts already fetched stay as they are.
    pub fn set_locale(&self, locale: &str) -> Result<(), Error> {
        let locale = CString::new(locale).map_err(|_| Error::InteriorNul)?;
        // SAFETY: libobs is running on this thread (we hold the Context);
        // libobs copies the string and reloads each module's locale.
        unsafe { sys::obs_set_locale(locale.as_ptr()) };
        Ok(())
    }

    /// Whether libobs reports itself as initialised.
    pub fn is_initialized(&self) -> bool {
        // SAFETY: no preconditions; reads a global flag.
        unsafe { sys::obs_initialized() }
    }

    /// Sets up (or changes) the video pipeline on Direct3D 11, on macOS on
    /// OpenGL.
    /// Fails while an output is active.
    pub fn reset_video(&self, settings: &VideoSettings) -> Result<(), Error> {
        let module = graphics_module();
        let mut ovi = sys::obs_video_info {
            graphics_module: module.as_ptr(),
            fps_num: settings.fps_num,
            fps_den: settings.fps_den,
            base_width: settings.base_width,
            base_height: settings.base_height,
            output_width: settings.output_width,
            output_height: settings.output_height,
            output_format: sys::VIDEO_FORMAT_NV12,
            adapter: settings.adapter,
            gpu_conversion: true,
            colorspace: sys::VIDEO_CS_709,
            range: sys::VIDEO_RANGE_PARTIAL,
            scale_type: sys::OBS_SCALE_BICUBIC,
        };
        // SAFETY: ovi is fully initialised and only read during the call, as
        // is the module name. libobs is running (&self).
        let code = unsafe { sys::obs_reset_video(&mut ovi) };
        match code {
            0 => Ok(()),
            code => Err(Error::VideoReset(code)),
        }
    }

    /// Sets up the audio pipeline (stereo). Must be called once before any
    /// audio source or encoder is created.
    pub fn reset_audio(&self, settings: &AudioSettings) -> Result<(), Error> {
        let oai = sys::obs_audio_info2 {
            samples_per_sec: settings.sample_rate,
            speakers: sys::SPEAKERS_STEREO,
            max_buffering_ms: 0,
            fixed_buffering: false,
        };
        // SAFETY: oai is fully initialised and only read. libobs is running.
        if unsafe { sys::obs_reset_audio2(&oai) } {
            Ok(())
        } else {
            Err(Error::AudioReset)
        }
    }

    /// Loads every compatible plugin from the runtime's plugin folder, then
    /// from each of `user_dirs` that exists (plugins installed by the user,
    /// in the OBS layout `<name>/bin/64bit/<name>.dll` + `<name>/data`, or
    /// `<name>/<name>.dll` + `<name>/data`), and then tells all modules that
    /// loading is complete. A user plugin named like a loaded one is skipped.
    pub fn load_modules(&self, runtime: &RuntimePaths, user_dirs: &[PathBuf]) -> ModuleReport {
        let mut report = modules::load_from_dir(&runtime.plugins_dir);
        for dir in user_dirs.iter().filter(|d| d.is_dir()) {
            report.merge(modules::load_from_dir_except(dir, &report.loaded.clone()));
        }
        // SAFETY: libobs is running; called once after all modules are loaded.
        unsafe {
            sys::obs_post_load_modules();
            sys::obs_log_loaded_modules();
        }
        report
    }

    /// Registers a source type written in Rust (see [`crate::FrameSourceType`]).
    /// Do it before sources of the type are created or loaded.
    pub fn register_frame_source(&self, kind: &crate::FrameSourceType) {
        // libobs is running while `self` lives.
        crate::custom::register(kind);
    }

    /// Changes a registered type's name and labels to those of `kind`,
    /// after the UI's language changed. Its settings stay the same ones.
    pub fn set_frame_source_texts(&self, kind: &crate::FrameSourceType) {
        crate::custom::set_texts(kind);
    }

    /// Registers the Spout2 receiver (VTube Studio and other senders),
    /// with its name, its sender setting's label and the text for picking
    /// a sender automatically, in the UI's language.
    pub fn register_spout_source(&self, name: &str, sender_label: &str, automatic: &str) {
        // libobs is running while `self` lives.
        crate::spout::set_texts(name, sender_label, automatic);
        crate::spout::register();
    }

    /// Changes the Spout2 receiver's texts, after the UI's language did.
    pub fn set_spout_texts(&self, name: &str, sender_label: &str, automatic: &str) {
        crate::spout::set_texts(name, sender_label, automatic);
    }

    /// Registered encoder ids, e.g. `obs_nvenc_h264_tex`, `obs_x264`.
    pub fn encoder_types(&self) -> Vec<String> {
        enum_ids(|i, id| {
            // SAFETY: libobs is running; `id` is a valid out-pointer.
            unsafe { sys::obs_enum_encoder_types(i, id) }
        })
    }

    /// Creates an input source, e.g. `monitor_capture`.
    pub fn create_source(&self, id: &str, name: &str, settings: &Data) -> Result<Source, Error> {
        #[cfg(target_os = "macos")]
        crate::mac::browser::prepare(id);
        let clean = crate::pictures::checked(id, settings, "");
        let settings = clean.as_ref().unwrap_or(settings);
        let (cid, cname) = (cstring(id), cstring(name));
        // SAFETY: libobs is running; strings and settings are valid for the
        // call. A null hotkey data pointer is allowed.
        let raw = unsafe {
            sys::obs_source_create(
                cid.as_ptr(),
                cname.as_ptr(),
                settings.as_ptr(),
                ptr::null_mut(),
            )
        };
        Source::from_owned(raw).ok_or_else(|| Error::CreateFailed {
            kind: "source",
            id: id.into(),
        })
    }

    /// Creates a private source: libobs neither lists it nor finds it by
    /// name, so it never clashes with the user's sources (e.g. overlays the
    /// app draws itself).
    pub fn create_private_source(
        &self,
        id: &str,
        name: &str,
        settings: &Data,
    ) -> Result<Source, Error> {
        #[cfg(target_os = "macos")]
        crate::mac::browser::prepare(id);
        let clean = crate::pictures::checked(id, settings, "");
        let settings = clean.as_ref().unwrap_or(settings);
        let (cid, cname) = (cstring(id), cstring(name));
        // SAFETY: libobs is running; strings and settings are valid for the call.
        let raw = unsafe {
            sys::obs_source_create_private(cid.as_ptr(), cname.as_ptr(), settings.as_ptr())
        };
        Source::from_owned(raw).ok_or_else(|| Error::CreateFailed {
            kind: "source",
            id: id.into(),
        })
    }

    /// Creates an empty private scene (see [`Context::create_private_source`]).
    pub fn create_private_scene(&self, name: &str) -> Result<Scene, Error> {
        let cname = cstring(name);
        // SAFETY: libobs is running; the name is valid for the call.
        let raw = unsafe { sys::obs_scene_create_private(cname.as_ptr()) };
        Scene::from_owned(raw).ok_or_else(|| Error::CreateFailed {
            kind: "scene",
            id: name.into(),
        })
    }

    /// Creates an empty scene.
    pub fn create_scene(&self, name: &str) -> Result<Scene, Error> {
        let cname = cstring(name);
        // SAFETY: libobs is running; the name is valid for the call.
        let raw = unsafe { sys::obs_scene_create(cname.as_ptr()) };
        Scene::from_owned(raw).ok_or_else(|| Error::CreateFailed {
            kind: "scene",
            id: name.into(),
        })
    }

    /// Creates a video encoder fed by the main video pipeline.
    pub fn create_video_encoder(
        &self,
        id: &str,
        name: &str,
        settings: &Data,
    ) -> Result<Encoder, Error> {
        let (cid, cname) = (cstring(id), cstring(name));
        // SAFETY: libobs is running; arguments are valid for the call. The
        // encoder is attached to obs_get_video(), which lives as long as the core.
        let raw = unsafe {
            let raw = sys::obs_video_encoder_create(
                cid.as_ptr(),
                cname.as_ptr(),
                settings.as_ptr(),
                ptr::null_mut(),
            );
            if !raw.is_null() {
                sys::obs_encoder_set_video(raw, sys::obs_get_video());
            }
            raw
        };
        Encoder::from_owned(raw).ok_or_else(|| Error::CreateFailed {
            kind: "video encoder",
            id: id.into(),
        })
    }

    /// Creates an audio encoder for one mixer track (0-based) of the main
    /// audio pipeline.
    pub fn create_audio_encoder(
        &self,
        id: &str,
        name: &str,
        settings: &Data,
        mixer: usize,
    ) -> Result<Encoder, Error> {
        let (cid, cname) = (cstring(id), cstring(name));
        // SAFETY: as in create_video_encoder, with obs_get_audio().
        let raw = unsafe {
            let raw = sys::obs_audio_encoder_create(
                cid.as_ptr(),
                cname.as_ptr(),
                settings.as_ptr(),
                mixer,
                ptr::null_mut(),
            );
            if !raw.is_null() {
                sys::obs_encoder_set_audio(raw, sys::obs_get_audio());
            }
            raw
        };
        Encoder::from_owned(raw).ok_or_else(|| Error::CreateFailed {
            kind: "audio encoder",
            id: id.into(),
        })
    }

    /// Creates an output, e.g. `ffmpeg_muxer` for recording to a file.
    pub fn create_output(&self, id: &str, name: &str, settings: &Data) -> Result<Output, Error> {
        let (cid, cname) = (cstring(id), cstring(name));
        // SAFETY: libobs is running; arguments are valid for the call.
        let raw = unsafe {
            sys::obs_output_create(
                cid.as_ptr(),
                cname.as_ptr(),
                settings.as_ptr(),
                ptr::null_mut(),
            )
        };
        Output::from_owned(raw).ok_or_else(|| Error::CreateFailed {
            kind: "output",
            id: id.into(),
        })
    }

    /// Creates a stream service, e.g. `rtmp_custom` with `server` and `key`.
    pub fn create_service(&self, id: &str, name: &str, settings: &Data) -> Result<Service, Error> {
        let (cid, cname) = (cstring(id), cstring(name));
        // SAFETY: libobs is running; arguments are valid for the call.
        let raw = unsafe {
            sys::obs_service_create(
                cid.as_ptr(),
                cname.as_ptr(),
                settings.as_ptr(),
                ptr::null_mut(),
            )
        };
        Service::from_owned(raw).ok_or_else(|| Error::CreateFailed {
            kind: "service",
            id: id.into(),
        })
    }

    /// The render loop's counters since startup.
    pub fn render_stats(&self) -> RenderStats {
        // SAFETY: libobs is running; these read counters of the video thread.
        unsafe {
            RenderStats {
                active_fps: sys::obs_get_active_fps(),
                average_frame_time_ns: sys::obs_get_average_frame_time_ns(),
                total_frames: sys::obs_get_total_frames(),
                lagged_frames: sys::obs_get_lagged_frames(),
            }
        }
    }

    /// Creates a display that renders the main view into `window`, sized
    /// `width`×`height` physical pixels, on a background of `background`
    /// (RGB). The display starts enabled.
    ///
    /// Keep the window alive until the display is dropped. Direct3D checks
    /// window handles, so an invalid one makes creation fail, and a window
    /// destroyed too early only makes presenting fail (with logged errors).
    pub fn create_display(
        &self,
        window: NativeWindow,
        width: u32,
        height: u32,
        background: [u8; 3],
    ) -> Result<Display, Error> {
        let [r, g, b] = background;
        // SAFETY: libobs is running (&self). The window handle is checked by
        // DXGI, or on macOS in there.
        unsafe { Display::create(window, width, height, display_color(r, g, b)) }.ok_or(
            Error::CreateFailed {
                kind: "display",
                id: format!("window {:#x}", window.0),
            },
        )
    }

    /// Puts a source or scene on an output channel. Channel 0 is the main
    /// video; 1–6 are global audio sources (desktop audio, mic, …).
    /// `None` clears the channel.
    pub fn set_output_source(&self, channel: u32, source: Option<&dyn AsSource>) {
        let raw = source.map_or(ptr::null_mut(), |s| s.source_ptr());
        // SAFETY: libobs is running; raw is null or a live source, and libobs
        // takes its own reference.
        unsafe { sys::obs_set_output_source(channel, raw) };
    }

    /// Sets the device that monitored sources play on (OBS's Settings →
    /// Audio → Advanced → Monitoring Device). `("Default", "default")` is
    /// the system's default output. False if libobs refused it.
    pub fn set_audio_monitoring_device(&self, name: &str, id: &str) -> bool {
        let (cname, cid) = (cstring(name), cstring(id));
        // SAFETY: libobs is running; both strings are valid for the call
        // and libobs copies them.
        unsafe { sys::obs_set_audio_monitoring_device(cname.as_ptr(), cid.as_ptr()) }
    }

    /// The monitoring device as `(name, id)`.
    pub fn audio_monitoring_device(&self) -> (String, String) {
        let mut name: *const c_char = ptr::null();
        let mut id: *const c_char = ptr::null();
        // SAFETY: libobs is running; it writes pointers to its own strings,
        // which stay valid until the device changes, on this thread.
        unsafe { sys::obs_get_audio_monitoring_device(&mut name, &mut id) };
        let text = |p: *const c_char| {
            if p.is_null() {
                String::new()
            } else {
                // SAFETY: a non-null pointer from libobs to a C string.
                unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
            }
        };
        (text(name), text(id))
    }

    /// The choices of a string list property of a source type, without a
    /// source, e.g. the `device_id` list of `wasapi_input_capture` (the
    /// audio devices, as OBS's global audio settings list them). Empty if
    /// the type or the property is unknown.
    pub fn type_list_items(&self, type_id: &str, property: &str) -> Vec<crate::ListItem> {
        // These two of macOS crash when they are asked without a source.
        if ["screen_capture", "sck_audio_capture"].contains(&type_id) {
            return Vec::new();
        }
        let id = cstring(type_id);
        // SAFETY: libobs is running and the id is valid for the call.
        // obs_get_source_properties returns a new properties object (or
        // null), which take_list_items destroys.
        unsafe {
            crate::objects::take_list_items(sys::obs_get_source_properties(id.as_ptr()), property)
        }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        let mut generation = GENERATION.write().unwrap_or_else(|e| e.into_inner());
        // SAFETY: this Context started libobs on this thread (it is !Send)
        // and is the only one. The write lock keeps every handle release out
        // while libobs shuts down.
        //
        // Teardown follows the OBS frontend (OBSBasic::ClearSceneData):
        // obs_shutdown frees the registered source types before it destroys
        // leftover sources, and the main canvas holds its own reference to
        // every scene. So everything must be gone before obs_shutdown:
        // clear the channels, remove all scenes and sources (dropping the
        // canvas references), and let the video, audio and destroy threads
        // finish releasing them.
        unsafe {
            for channel in 0..sys::MAX_CHANNELS {
                sys::obs_set_output_source(channel, ptr::null_mut());
            }
            sys::obs_enum_scenes(Some(remove_source), ptr::null_mut());
            sys::obs_enum_sources(Some(remove_source), ptr::null_mut());
            while sys::obs_wait_for_destroy_queue() {}
            // No source is left that shows one.
            #[cfg(windows)]
            crate::parked::finish();
            shut_down();
        }
        *generation = 0;
    }
}

/// # Safety
/// libobs must be running, and nobody else use it.
unsafe fn shut_down() {
    // SAFETY: per the contract.
    #[cfg(windows)]
    unsafe {
        sys::obs_shutdown();
    }
    // Chromium ends with its plugin, on the thread it was started on.
    // SAFETY: per the contract.
    #[cfg(target_os = "macos")]
    crate::mac::run_on_main(|| unsafe { sys::obs_shutdown() });
}

unsafe extern "C" fn remove_source(
    _: *mut std::ffi::c_void,
    source: *mut sys::obs_source_t,
) -> bool {
    // SAFETY: called by obs_enum_* with a live source it holds a reference to.
    unsafe { sys::obs_source_remove(source) };
    true
}

/// libobs wants UTF-8 paths with forward slashes.
pub(crate) fn path_cstring(path: &Path) -> Result<CString, Error> {
    let s = path.to_str().ok_or(Error::NonUtf8Path)?.replace('\\', "/");
    CString::new(s).map_err(|_| Error::InteriorNul)
}

fn enum_ids(mut next: impl FnMut(usize, *mut *const c_char) -> bool) -> Vec<String> {
    let mut ids = Vec::new();
    let mut id: *const c_char = ptr::null();
    let mut i = 0;
    while next(i, &mut id) {
        if !id.is_null() {
            // SAFETY: libobs returns a static, NUL-terminated id string.
            ids.push(unsafe { CStr::from_ptr(id) }.to_string_lossy().into_owned());
        }
        i += 1;
    }
    ids
}

#[cfg(windows)]
fn graphics_module() -> CString {
    c"libobs-d3d11".into()
}

/// OBS' own choice on macOS, too: it calls its Metal renderer experimental.
/// `ONYXCAST_RENDERER=metal` takes that one.
#[cfg(target_os = "macos")]
fn graphics_module() -> CString {
    let metal = std::env::var_os("ONYXCAST_RENDERER").is_some_and(|r| r == "metal");
    let name = if metal {
        "libobs-metal.dylib"
    } else {
        "libobs-opengl.dylib"
    };
    // Beside libobs.framework, wherever that was found.
    let file = (crate::mac::library::loaded().into_iter())
        .find(|p| p.file_name() == Some("libobs".as_ref()))
        .and_then(|p| {
            let framework = (p.ancestors()).find(|a| a.ends_with("libobs.framework"))?;
            Some(framework.parent()?.join(name))
        });
    let file = file.unwrap_or_else(|| name.into());
    path_cstring(&file).unwrap_or_else(|_| c"libobs-opengl.dylib".into())
}

/// Only Windows has to be told where libraries are.
#[cfg(target_os = "macos")]
pub(crate) fn add_dll_directory(_dir: &Path) {}

/// libobs loads plugins and the D3D11 renderer with
/// `LOAD_LIBRARY_SEARCH_DEFAULT_DIRS`, which ignores PATH. Registering the
/// runtime's bin folder lets their dependencies resolve wherever the
/// executable lives.
#[cfg(windows)]
pub(crate) fn add_dll_directory(dir: &Path) {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AddDllDirectory(new_directory: *const u16) -> *mut core::ffi::c_void;
    }

    let Ok(abs) = std::path::absolute(dir) else {
        return;
    };
    let wide: Vec<u16> = abs.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 absolute path, valid for the call.
    if unsafe { AddDllDirectory(wide.as_ptr()) }.is_null() {
        log::warn!("AddDllDirectory({}) failed", abs.display());
    }
}
