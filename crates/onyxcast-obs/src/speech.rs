//! Speech recognition on this PC for the live captions (`docs/concept.md`
//! §5.33): sherpa-onnx' C API, loaded at run time.
//!
//! The library and its models are an optional download, so the app builds
//! and starts without them; nothing here is linked. The declarations below
//! are those of `sherpa-onnx/c-api/c-api.h` in [`SPEECH_LIBRARY_VERSION`];
//! their layout changes between versions, so the library must be exactly
//! that one (the app checks its SHA-256 before it is loaded).

use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[cfg(windows)]
use windows_sys::Win32::Foundation::{GetLastError, HMODULE as Module};
#[cfg(windows)]
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

/// The version of sherpa-onnx the declarations here are from.
pub const SPEECH_LIBRARY_VERSION: &str = "2.0.4";
/// The library's files; the first one loads the second.
pub const SPEECH_LIBRARY: &str = if cfg!(windows) {
    "sherpa-onnx-c-api.dll"
} else {
    "libsherpa-onnx-c-api.dylib"
};
pub const SPEECH_RUNTIME: &str = if cfg!(windows) {
    "onnxruntime.dll"
} else {
    "libonnxruntime.dylib"
};

/// The sample rate the models work with. Other rates are converted.
const MODEL_RATE: i32 = 16_000;

/// Why speech can't be recognised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechError {
    /// The library didn't load, with Windows' error code.
    Library(u32),
    /// Another program part has loaded a different `onnxruntime.dll`,
    /// which Windows would hand to our library instead of its own.
    OtherRuntime(PathBuf),
    /// It isn't the version these declarations are for.
    Version(String),
    /// The model's files are missing or damaged.
    Model,
}

impl fmt::Display for SpeechError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Library(code) => write!(f, "the speech library did not load (error {code})"),
            Self::OtherRuntime(path) => {
                write!(f, "another {SPEECH_RUNTIME} is in use: {}", path.display())
            }
            Self::Version(found) => write!(f, "speech library {found} is not supported"),
            Self::Model => f.write_str("the speech model did not load"),
        }
    }
}

impl std::error::Error for SpeechError {}

/// Where the library and a streaming transducer model are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeechFiles {
    /// The folder with [`SPEECH_LIBRARY`] and [`SPEECH_RUNTIME`].
    pub library_dir: PathBuf,
    pub encoder: PathBuf,
    pub decoder: PathBuf,
    pub joiner: PathBuf,
    pub tokens: PathBuf,
}

// --- The C API -------------------------------------------------------------------

#[repr(C)]
struct Transducer {
    encoder: *const c_char,
    decoder: *const c_char,
    joiner: *const c_char,
}

#[repr(C)]
struct ModelConfig {
    transducer: Transducer,
    paraformer: [*const c_char; 2],
    zipformer2_ctc: *const c_char,
    tokens: *const c_char,
    num_threads: i32,
    provider: *const c_char,
    debug: i32,
    model_type: *const c_char,
    modeling_unit: *const c_char,
    bpe_vocab: *const c_char,
    tokens_buf: *const c_char,
    tokens_buf_size: i32,
    nemo_ctc: *const c_char,
    t_one_ctc: *const c_char,
    kaldi: *const c_char,
}

#[repr(C)]
struct RecognizerConfig {
    sample_rate: i32,
    feature_dim: i32,
    model: ModelConfig,
    decoding_method: *const c_char,
    max_active_paths: i32,
    enable_endpoint: i32,
    rule1_min_trailing_silence: f32,
    rule2_min_trailing_silence: f32,
    rule3_min_utterance_length: f32,
    hotwords_file: *const c_char,
    hotwords_score: f32,
    ctc_graph: *const c_char,
    ctc_max_active: i32,
    rule_fsts: *const c_char,
    rule_fars: *const c_char,
    blank_penalty: f32,
    hotwords_buf: *const c_char,
    hotwords_buf_size: i32,
    homophones: [*const c_char; 3],
}

#[repr(C)]
struct RawResult {
    text: *const c_char,
    tokens: *const c_char,
    tokens_arr: *const *const c_char,
    timestamps: *const f32,
    count: i32,
    json: *const c_char,
}

type Handle = *const c_void;

// The signatures in c-api.h; most take the recognizer, then the stream.
type Version = unsafe extern "C" fn() -> *const c_char;
type Create = unsafe extern "C" fn(*const RecognizerConfig) -> Handle;
type Destroy = unsafe extern "C" fn(Handle);
type CreateStream = unsafe extern "C" fn(Handle) -> Handle;
type Accept = unsafe extern "C" fn(Handle, i32, *const f32, i32);
type Ask = unsafe extern "C" fn(Handle, Handle) -> i32;
type Act = unsafe extern "C" fn(Handle, Handle);
type TakeResult = unsafe extern "C" fn(Handle, Handle) -> *const RawResult;
type DestroyResult = unsafe extern "C" fn(*const RawResult);

/// The functions used, from the loaded library.
#[derive(Clone, Copy)]
struct Api {
    version: Version,
    create: Create,
    destroy: Destroy,
    create_stream: CreateStream,
    destroy_stream: Destroy,
    accept: Accept,
    is_ready: Ask,
    decode: Act,
    result: TakeResult,
    destroy_result: DestroyResult,
    reset: Act,
    is_endpoint: Ask,
}

/// The loaded library, once per process. It is never unloaded: ONNX
/// Runtime keeps threads and state of its own that don't survive that.
static LOADED: Mutex<Option<Api>> = Mutex::new(None);

#[cfg(target_os = "macos")]
type Module = std::ptr::NonNull<c_void>;

#[cfg(target_os = "macos")]
fn load_dll(path: &Path) -> Result<Module, SpeechError> {
    crate::mac::library::open(path).ok_or(SpeechError::Library(0))
}

/// The file of a library this process has already loaded under `name`.
#[cfg(target_os = "macos")]
fn loaded_dll(name: &str) -> Option<PathBuf> {
    (crate::mac::library::loaded().into_iter()).find(|p| p.file_name() == Some(name.as_ref()))
}

#[cfg(target_os = "macos")]
fn function(module: Module, name: &CStr) -> Option<unsafe extern "system" fn() -> isize> {
    let found = crate::mac::library::symbol(module, name)?;
    // SAFETY: a function; the caller gives it its own type.
    Some(unsafe {
        std::mem::transmute::<std::ptr::NonNull<c_void>, unsafe extern "system" fn() -> isize>(
            found,
        )
    })
}

#[cfg(windows)]
fn function(module: Module, name: &CStr) -> Option<unsafe extern "system" fn() -> isize> {
    // SAFETY: the module stays loaded; name is NUL-terminated.
    unsafe { GetProcAddress(module, name.as_ptr().cast()) }
}

#[cfg(windows)]
fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt as _;
    path.as_os_str().encode_wide().chain([0]).collect()
}

#[cfg(windows)]
fn load_dll(path: &Path) -> Result<Module, SpeechError> {
    let name = wide(path);
    // SAFETY: a NUL-terminated absolute path; what it needs is searched in
    // its own folder and System32 only.
    let module = unsafe {
        LoadLibraryExW(
            name.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        // SAFETY: no preconditions.
        return Err(SpeechError::Library(unsafe { GetLastError() }));
    }
    Ok(module)
}

/// The file of a DLL this process has already loaded under `name`.
#[cfg(windows)]
fn loaded_dll(name: &str) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt as _;
    let name = wide(Path::new(name));
    let mut path = [0u16; 1024];
    // SAFETY: name is NUL-terminated; the buffer's length is passed on. The
    // handle isn't kept.
    let length = unsafe {
        let module = GetModuleHandleW(name.as_ptr());
        if module.is_null() {
            return None;
        }
        GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32) as usize
    };
    Some(std::ffi::OsString::from_wide(&path[..length.min(path.len())]).into())
}

fn load(dir: &Path) -> Result<Api, SpeechError> {
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(api) = *loaded {
        return Ok(api);
    }
    if let Some(other) = loaded_dll(SPEECH_RUNTIME)
        && other != dir.join(SPEECH_RUNTIME)
    {
        return Err(SpeechError::OtherRuntime(other));
    }
    load_dll(&dir.join(SPEECH_RUNTIME))?;
    let module = load_dll(&dir.join(SPEECH_LIBRARY))?;
    let symbol = |name: &CStr| {
        function(module, name)
            .ok_or_else(|| SpeechError::Version(name.to_string_lossy().into_owned()))
    };
    // SAFETY: each function has the signature c-api.h declares for its name
    // in the version checked below; the library is never unloaded.
    let api = unsafe {
        use std::mem::transmute as f;
        type P = unsafe extern "system" fn() -> isize;
        Api {
            version: f::<P, Version>(symbol(c"SherpaOnnxGetVersionStr")?),
            create: f::<P, Create>(symbol(c"SherpaOnnxCreateOnlineRecognizer")?),
            destroy: f::<P, Destroy>(symbol(c"SherpaOnnxDestroyOnlineRecognizer")?),
            create_stream: f::<P, CreateStream>(symbol(c"SherpaOnnxCreateOnlineStream")?),
            destroy_stream: f::<P, Destroy>(symbol(c"SherpaOnnxDestroyOnlineStream")?),
            accept: f::<P, Accept>(symbol(c"SherpaOnnxOnlineStreamAcceptWaveform")?),
            is_ready: f::<P, Ask>(symbol(c"SherpaOnnxIsOnlineStreamReady")?),
            decode: f::<P, Act>(symbol(c"SherpaOnnxDecodeOnlineStream")?),
            result: f::<P, TakeResult>(symbol(c"SherpaOnnxGetOnlineStreamResult")?),
            destroy_result: f::<P, DestroyResult>(symbol(
                c"SherpaOnnxDestroyOnlineRecognizerResult",
            )?),
            reset: f::<P, Act>(symbol(c"SherpaOnnxOnlineStreamReset")?),
            is_endpoint: f::<P, Ask>(symbol(c"SherpaOnnxOnlineStreamIsEndpoint")?),
        }
    };
    // SAFETY: returns a static string.
    let version = unsafe { CStr::from_ptr((api.version)()) }.to_string_lossy();
    if version != SPEECH_LIBRARY_VERSION {
        return Err(SpeechError::Version(version.into_owned()));
    }
    *loaded = Some(api);
    Ok(api)
}

// --- The safe side ---------------------------------------------------------------

/// When a sentence counts as over (see [`Recognizer::is_endpoint`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Endpoint {
    /// Seconds of silence after words that end a sentence.
    pub pause: f32,
    /// Seconds after which one is cut anyway.
    pub longest: f32,
}

/// A piece of recognised text and when it was said, in seconds since the
/// [`Recognizer`] was opened or [`restart`](Recognizer::restart)ed. Several
/// make up a word: a new one starts with a space.
#[derive(Debug, Clone, PartialEq)]
pub struct SpeechToken {
    pub text: String,
    pub at: f32,
}

/// Recognises speech while it comes in. Belongs to the thread it was
/// opened on; [`decode`](Self::decode) does the work there.
pub struct Recognizer {
    api: Api,
    recognizer: Handle,
    stream: Handle,
}

impl Recognizer {
    /// Loads the library (once) and the model, which takes one core for
    /// some seconds. Check the files first: the library ends the whole
    /// program over some damaged ones.
    ///
    /// It works on the calling thread only: more threads would spin next
    /// to the game for nothing.
    pub fn open(files: &SpeechFiles, endpoint: Endpoint) -> Result<Self, SpeechError> {
        let api = load(&files.library_dir)?;
        let path = |p: &Path| {
            p.is_file()
                .then(|| p.to_str())
                .flatten()
                .and_then(|p| CString::new(p).ok())
                .ok_or(SpeechError::Model)
        };
        let (encoder, decoder, joiner) = (
            path(&files.encoder)?,
            path(&files.decoder)?,
            path(&files.joiner)?,
        );
        let tokens = path(&files.tokens)?;
        let null = std::ptr::null();
        let config = RecognizerConfig {
            sample_rate: MODEL_RATE,
            feature_dim: 80,
            model: ModelConfig {
                transducer: Transducer {
                    encoder: encoder.as_ptr(),
                    decoder: decoder.as_ptr(),
                    joiner: joiner.as_ptr(),
                },
                paraformer: [null; 2],
                zipformer2_ctc: null,
                tokens: tokens.as_ptr(),
                num_threads: 1,
                provider: c"cpu".as_ptr(),
                debug: 0,
                model_type: null,
                modeling_unit: null,
                bpe_vocab: null,
                tokens_buf: null,
                tokens_buf_size: 0,
                nemo_ctc: null,
                t_one_ctc: null,
                kaldi: null,
            },
            decoding_method: c"greedy_search".as_ptr(),
            max_active_paths: 4,
            enable_endpoint: 1,
            // Silence without words has nothing to end.
            rule1_min_trailing_silence: 10.0,
            rule2_min_trailing_silence: endpoint.pause,
            rule3_min_utterance_length: endpoint.longest,
            hotwords_file: null,
            hotwords_score: 0.0,
            ctc_graph: null,
            ctc_max_active: 0,
            rule_fsts: null,
            rule_fars: null,
            blank_penalty: 0.0,
            hotwords_buf: null,
            hotwords_buf_size: 0,
            homophones: [null; 3],
        };
        // SAFETY: the configuration and its strings live through the call
        // and are copied by it.
        let recognizer = unsafe { (api.create)(&config) };
        if recognizer.is_null() {
            return Err(SpeechError::Model);
        }
        // SAFETY: the recognizer is live.
        let stream = unsafe { (api.create_stream)(recognizer) };
        if stream.is_null() {
            // SAFETY: created above and not used again.
            unsafe { (api.destroy)(recognizer) };
            return Err(SpeechError::Model);
        }
        Ok(Self {
            api,
            recognizer,
            stream,
        })
    }

    /// Takes the next piece of mono sound.
    pub fn accept(&mut self, rate: u32, samples: &[f32]) {
        // SAFETY: the stream is live; the samples are only read in the call.
        unsafe {
            (self.api.accept)(
                self.stream,
                rate as i32,
                samples.as_ptr(),
                samples.len() as i32,
            );
        }
    }

    /// Recognises what has come in, as far as the model's step (some
    /// tenths of a second) allows. Returns whether it did anything.
    pub fn decode(&mut self) -> bool {
        let mut any = false;
        // SAFETY: both are live and used on this thread only; decode is
        // called when the stream is ready, as it demands.
        unsafe {
            while (self.api.is_ready)(self.recognizer, self.stream) == 1 {
                (self.api.decode)(self.recognizer, self.stream);
                any = true;
            }
        }
        any
    }

    /// What was said since the last [`reset`](Self::reset).
    pub fn tokens(&self) -> Vec<SpeechToken> {
        // SAFETY: both are live. The result is ours until it is destroyed;
        // its arrays have `count` entries, the times may be missing.
        unsafe {
            let raw = (self.api.result)(self.recognizer, self.stream);
            if raw.is_null() {
                return Vec::new();
            }
            let result = &*raw;
            let since = if result.json.is_null() {
                0.0
            } else {
                start_time(&CStr::from_ptr(result.json).to_string_lossy())
            };
            let tokens = if result.tokens_arr.is_null() {
                Vec::new()
            } else {
                (0..result.count.max(0) as usize)
                    .map(|i| SpeechToken {
                        text: CStr::from_ptr(*result.tokens_arr.add(i))
                            .to_string_lossy()
                            .into_owned(),
                        at: since
                            + if result.timestamps.is_null() {
                                0.0
                            } else {
                                *result.timestamps.add(i)
                            },
                    })
                    .collect()
            };
            (self.api.destroy_result)(raw);
            tokens
        }
    }

    /// Whether a sentence has ended; [`reset`](Self::reset) starts the next.
    pub fn is_endpoint(&self) -> bool {
        // SAFETY: both are live.
        unsafe { (self.api.is_endpoint)(self.recognizer, self.stream) == 1 }
    }

    /// Begins a new sentence in the same sound.
    pub fn reset(&mut self) {
        // SAFETY: both are live.
        unsafe { (self.api.reset)(self.recognizer, self.stream) };
    }

    /// Forgets everything heard, for sound that doesn't follow on it.
    pub fn restart(&mut self) {
        // SAFETY: the recognizer is live; the old stream is ours and only
        // replaced when there is a new one.
        unsafe {
            let stream = (self.api.create_stream)(self.recognizer);
            if !stream.is_null() {
                (self.api.destroy_stream)(self.stream);
                self.stream = stream;
            }
        }
    }
}

impl Drop for Recognizer {
    fn drop(&mut self) {
        // SAFETY: both are ours and not used again; the stream goes first.
        unsafe {
            (self.api.destroy_stream)(self.stream);
            (self.api.destroy)(self.recognizer);
        }
    }
}

/// The library tells times since the last [`Recognizer::reset`], and when
/// that was only in its JSON.
fn start_time(json: &str) -> f32 {
    json.rsplit_once("\"start_time\":")
        .and_then(|(_, rest)| rest.split([',', '}']).next()?.trim().parse().ok())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_time_is_read_from_the_json() {
        let json = r#"{ "text": "\"start_time\": 9", "segment": 0, "start_time": 12.80, "is_final": false}"#;
        assert_eq!(start_time(json), 12.8);
        assert_eq!(start_time("{}"), 0.0);
    }

    #[test]
    fn missing_files_are_an_error() {
        let nowhere = PathBuf::from(r"C:\onyxcast-no-such-folder");
        let files = SpeechFiles {
            library_dir: nowhere.clone(),
            encoder: nowhere.clone(),
            decoder: nowhere.clone(),
            joiner: nowhere.clone(),
            tokens: nowhere,
        };
        let endpoint = Endpoint {
            pause: 0.8,
            longest: 30.0,
        };
        assert!(matches!(
            Recognizer::open(&files, endpoint),
            Err(SpeechError::Library(_) | SpeechError::OtherRuntime(_))
        ));
    }
}
