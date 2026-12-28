//! Cuts a part out of a video file into a new one, without encoding it
//! again (`docs/concept.md` §5.42), with the FFmpeg libraries libobs brings
//! along.
//!
//! libobs has no function for this, and FFmpeg's headers don't come with
//! it, so the few structs used are declared here up to the last field that
//! is needed. They only hold for the major version checked in [`Api::load`]:
//! FFmpeg doesn't move fields within one.

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::time::Duration;

#[cfg(windows)]
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LoadLibraryExW,
};

/// The major version of avformat and avcodec these declarations are for.
const MAJOR: c_uint = 62;

#[repr(C)]
#[derive(Clone, Copy)]
struct Rational {
    num: c_int,
    den: c_int,
}

const MICROS: Rational = Rational {
    num: 1,
    den: 1_000_000,
};
/// No time is known.
const NO_TIME: i64 = i64::MIN;

#[repr(C)]
struct FormatContext {
    class: *const c_void,
    input: *const c_void,
    output: *const c_void,
    private: *mut c_void,
    io: *mut c_void,
    flags: c_int,
    stream_count: c_uint,
    streams: *mut *mut Stream,
    group_count: c_uint,
    groups: *mut c_void,
    chapter_count: c_uint,
    chapters: *mut c_void,
    url: *mut c_char,
    /// In microseconds.
    start_time: i64,
}

#[repr(C)]
struct Stream {
    class: *const c_void,
    index: c_int,
    id: c_int,
    codec: *mut CodecParameters,
    private: *mut c_void,
    time_base: Rational,
    start_time: i64,
    duration: i64,
    frame_count: i64,
    disposition: c_int,
    discard: c_int,
    aspect: Rational,
    metadata: *mut c_void,
}

#[repr(C)]
struct CodecParameters {
    /// 0: video, 1: audio.
    kind: c_int,
    id: c_int,
    /// Depends on the container.
    tag: u32,
}

#[repr(C)]
struct Packet {
    buffer: *mut c_void,
    pts: i64,
    dts: i64,
    data: *mut u8,
    size: c_int,
    stream: c_int,
    flags: c_int,
    side_data: *mut c_void,
    side_data_count: c_int,
    duration: i64,
    position: i64,
}

const VIDEO: c_int = 0;
const AUDIO: c_int = 1;
const KEY_FRAME: c_int = 1;
const SEEK_BACKWARD: c_int = 1;
const IO_WRITE: c_int = 2;
/// `AVERROR_EOF`.
const END_OF_FILE: c_int = -0x2046_4F45;

/// FFmpeg's libraries, as [`module`] finds them.
struct Libraries {
    avformat: *mut c_void,
    avcodec: *mut c_void,
    avutil: *mut c_void,
}

macro_rules! api {
    ($($module:ident $name:ident($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        /// The functions of FFmpeg that are used.
        #[derive(Clone, Copy)]
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Api {
            fn load() -> Result<Self, CutError> {
                let libraries = Libraries {
                    avformat: module("avformat", "62")?,
                    avcodec: module("avcodec", "62")?,
                    avutil: module("avutil", "60")?,
                };
                // SAFETY: each function has the signature FFmpeg's headers
                // declare for its name in this major version, which is in
                // the DLL's name and checked below. The libraries stay
                // loaded.
                let api = unsafe {
                    Self {
                        $($name: std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            unsafe extern "C" fn($($arg),*) $(-> $ret)?,
                        >(symbol(libraries.$module, concat!(stringify!($name), "\0"))?),)*
                    }
                };
                // SAFETY: no preconditions.
                let version = unsafe { ((api.avformat_version)() >> 16, (api.avcodec_version)() >> 16) };
                if version != (MAJOR, MAJOR) {
                    return Err(CutError::Library);
                }
                Ok(api)
            }
        }
    };
}

api! {
    avformat avformat_version() -> c_uint;
    avcodec avcodec_version() -> c_uint;
    avformat avformat_open_input(*mut *mut FormatContext, *const c_char, *const c_void, *mut *mut c_void) -> c_int;
    avformat avformat_find_stream_info(*mut FormatContext, *mut *mut c_void) -> c_int;
    avformat avformat_close_input(*mut *mut FormatContext);
    avformat avformat_alloc_output_context2(*mut *mut FormatContext, *const c_void, *const c_char, *const c_char) -> c_int;
    avformat avformat_free_context(*mut FormatContext);
    avformat avformat_new_stream(*mut FormatContext, *const c_void) -> *mut Stream;
    avformat avio_open(*mut *mut c_void, *const c_char, c_int) -> c_int;
    avformat avio_closep(*mut *mut c_void) -> c_int;
    avformat avformat_write_header(*mut FormatContext, *mut *mut c_void) -> c_int;
    avformat av_write_trailer(*mut FormatContext) -> c_int;
    avformat av_interleaved_write_frame(*mut FormatContext, *mut Packet) -> c_int;
    avformat av_read_frame(*mut FormatContext, *mut Packet) -> c_int;
    avformat av_seek_frame(*mut FormatContext, c_int, i64, c_int) -> c_int;
    avcodec avcodec_parameters_copy(*mut CodecParameters, *const CodecParameters) -> c_int;
    avcodec av_packet_alloc() -> *mut Packet;
    avcodec av_packet_free(*mut *mut Packet);
    avcodec av_packet_unref(*mut Packet);
    avutil av_dict_copy(*mut *mut c_void, *const c_void, c_int) -> c_int;
    avutil av_strerror(c_int, *mut c_char, usize) -> c_int;
}

/// Why a file couldn't be cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CutError {
    /// FFmpeg isn't there, or is another version.
    Library,
    /// There is no picture in this part of the file.
    Nothing,
    /// What FFmpeg said.
    Ffmpeg(String),
}

impl std::fmt::Display for CutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Library => f.write_str("FFmpeg not found"),
            Self::Nothing => f.write_str("nothing there"),
            Self::Ffmpeg(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for CutError {}

#[cfg(target_os = "macos")]
fn module(name: &str, _version: &str) -> Result<*mut c_void, CutError> {
    let file = format!("@rpath/lib{name}.dylib");
    let library = crate::mac::library::open(file.as_ref()).ok_or(CutError::Library)?;
    Ok(library.as_ptr())
}

#[cfg(windows)]
fn module(name: &str, version: &str) -> Result<*mut c_void, CutError> {
    let name: Vec<u16> = format!("{name}-{version}.dll")
        .encode_utf16()
        .chain([0])
        .collect();
    // SAFETY: a NUL-terminated name; the libraries are next to the app, and
    // usually loaded already. They are never unloaded.
    let module =
        unsafe { LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) };
    if module.is_null() {
        return Err(CutError::Library);
    }
    Ok(module)
}

/// `name` ends with a NUL.
#[cfg(target_os = "macos")]
fn symbol(
    module: *mut c_void,
    name: &str,
) -> Result<unsafe extern "system" fn() -> isize, CutError> {
    let name = CStr::from_bytes_with_nul(name.as_bytes()).map_err(|_| CutError::Library)?;
    let found = std::ptr::NonNull::new(module)
        .and_then(|m| crate::mac::library::symbol(m, name))
        .ok_or(CutError::Library)?;
    // SAFETY: a function; the caller gives it its own type.
    Ok(unsafe {
        std::mem::transmute::<std::ptr::NonNull<c_void>, unsafe extern "system" fn() -> isize>(
            found,
        )
    })
}

/// `name` ends with a NUL.
#[cfg(windows)]
fn symbol(
    module: *mut c_void,
    name: &str,
) -> Result<unsafe extern "system" fn() -> isize, CutError> {
    // SAFETY: a loaded module and a NUL-terminated name.
    unsafe { GetProcAddress(module, name.as_ptr()) }.ok_or(CutError::Library)
}

impl Api {
    fn check(&self, result: c_int) -> Result<(), CutError> {
        if result >= 0 {
            return Ok(());
        }
        let mut text: [c_char; 128] = [0; 128];
        // SAFETY: the buffer's length is passed on, and it ends with a NUL.
        let text = unsafe {
            (self.av_strerror)(result, text.as_mut_ptr(), text.len());
            CStr::from_ptr(text.as_ptr())
        };
        Err(CutError::Ffmpeg(text.to_string_lossy().into_owned()))
    }
}

/// A file being read.
struct Input {
    api: Api,
    context: *mut FormatContext,
}

impl Input {
    fn open(api: Api, file: &CStr) -> Result<Self, CutError> {
        let mut context = null_mut();
        // SAFETY: a NUL-terminated path; on failure nothing is left open.
        api.check(unsafe {
            (api.avformat_open_input)(&mut context, file.as_ptr(), null(), null_mut())
        })?;
        let input = Self { api, context };
        // SAFETY: the context was opened above.
        api.check(unsafe { (api.avformat_find_stream_info)(context, null_mut()) })?;
        Ok(input)
    }

    fn streams(&self) -> &[*mut Stream] {
        // SAFETY: FFmpeg keeps so many streams there while it is open.
        unsafe {
            let context = &*self.context;
            if context.streams.is_null() {
                return &[];
            }
            std::slice::from_raw_parts(context.streams, context.stream_count as usize)
        }
    }

    /// The file's first moment, in microseconds.
    fn start(&self) -> i64 {
        // SAFETY: open while self lives.
        match unsafe { (*self.context).start_time } {
            NO_TIME => 0,
            start => start,
        }
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        // SAFETY: opened in `open`, closed once.
        unsafe { (self.api.avformat_close_input)(&mut self.context) };
    }
}

/// A file being written.
struct Output {
    api: Api,
    context: *mut FormatContext,
}

impl Output {
    fn create(api: Api, file: &CStr) -> Result<Self, CutError> {
        let mut context = null_mut();
        // SAFETY: a NUL-terminated path, whose ending says the format.
        api.check(unsafe {
            (api.avformat_alloc_output_context2)(&mut context, null(), null(), file.as_ptr())
        })?;
        let output = Self { api, context };
        // SAFETY: the context is new and has no file yet.
        api.check(unsafe { (api.avio_open)(&mut (*context).io, file.as_ptr(), IO_WRITE) })?;
        Ok(output)
    }

    /// Adds a stream with the same content as `from`.
    fn add(&self, from: *const Stream) -> Result<*mut Stream, CutError> {
        let api = self.api;
        // SAFETY: both contexts are open; the new stream belongs to this
        // one, and FFmpeg copies what it is given.
        unsafe {
            let stream = (api.avformat_new_stream)(self.context, null());
            if stream.is_null() {
                return Err(CutError::Library);
            }
            api.check((api.avcodec_parameters_copy)(
                (*stream).codec,
                (*from).codec,
            ))?;
            (*(*stream).codec).tag = 0;
            (*stream).time_base = (*from).time_base;
            (*stream).aspect = (*from).aspect;
            (*stream).disposition = (*from).disposition;
            // The track's name.
            (api.av_dict_copy)(&mut (*stream).metadata, (*from).metadata, 0);
            Ok(stream)
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        // SAFETY: made in `create`, freed once; a file that isn't open is
        // skipped.
        unsafe {
            (self.api.avio_closep)(&mut (*self.context).io);
            (self.api.avformat_free_context)(self.context);
        }
    }
}

/// A packet that is used over and over.
struct Buffer {
    api: Api,
    packet: *mut Packet,
}

impl Buffer {
    fn new(api: Api) -> Result<Self, CutError> {
        // SAFETY: no preconditions.
        let packet = unsafe { (api.av_packet_alloc)() };
        if packet.is_null() {
            return Err(CutError::Library);
        }
        Ok(Self { api, packet })
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: allocated in `new`, freed once.
        unsafe { (self.api.av_packet_free)(&mut self.packet) };
    }
}

/// `time` in units of `from`, in units of `to`.
fn rescale(time: i64, from: Rational, to: Rational) -> i64 {
    let up = i128::from(time) * i128::from(from.num) * i128::from(to.den);
    let down = (i128::from(from.den) * i128::from(to.num)).max(1);
    // Rounded to the nearest, as FFmpeg does.
    let half = if up < 0 { -down / 2 } else { down / 2 };
    ((up + half) / down) as i64
}

/// A stream that is copied, and its time in the new file.
struct Copied {
    from: Rational,
    to: *mut Stream,
    is_video: bool,
    /// Past the end.
    done: bool,
}

/// Copies what is between `start` and `end` of `file` to `to`, whose ending
/// says the format. The new file begins with the last full picture before
/// `start`, up to a few seconds earlier: only there can a video begin that
/// isn't encoded again. Returns how much earlier that is. Can take a while
/// for long files.
pub fn cut_video(
    file: &Path,
    to: &Path,
    start: Duration,
    end: Duration,
) -> Result<Duration, CutError> {
    let api = Api::load()?;
    let path = |path: &Path| {
        CString::new(path.to_string_lossy().as_bytes()).map_err(|_| CutError::Nothing)
    };
    let input = Input::open(api, &path(file)?)?;
    let micros = |time: Duration| i64::try_from(time.as_micros()).unwrap_or(i64::MAX / 4);
    let start = input.start() + micros(start);
    let end = input.start() + micros(end);
    // SAFETY: the input is open; -1 stands for microseconds.
    api.check(unsafe { (api.av_seek_frame)(input.context, -1, start, SEEK_BACKWARD) })?;

    let output = Output::create(api, &path(to)?)?;
    let mut copied = Vec::new();
    for &stream in input.streams() {
        // SAFETY: a stream of the open input.
        let (kind, from) = unsafe { ((*(*stream).codec).kind, (*stream).time_base) };
        // OBS also writes chapters as a track of their own.
        copied.push(if matches!(kind, VIDEO | AUDIO) {
            Some(Copied {
                from,
                to: output.add(stream)?,
                is_video: kind == VIDEO,
                done: false,
            })
        } else {
            None
        });
    }
    if !copied.iter().flatten().any(|c| c.is_video) {
        return Err(CutError::Nothing);
    }
    // SAFETY: the output is open and has its streams.
    api.check(unsafe { (api.avformat_write_header)(output.context, null_mut()) })?;

    let buffer = Buffer::new(api)?;
    // Where the new file begins, once the first full picture came.
    let mut begin = None;
    loop {
        // SAFETY: the input is open and the packet empty.
        let read = unsafe { (api.av_read_frame)(input.context, buffer.packet) };
        if read == END_OF_FILE {
            break;
        }
        api.check(read)?;
        // SAFETY: `av_read_frame` filled it.
        let packet = unsafe { &mut *buffer.packet };
        let stream = usize::try_from(packet.stream).ok();
        let stream = stream.and_then(|i| copied.get_mut(i)?.as_mut());
        if let Some(stream) = stream.filter(|stream| !stream.done) {
            // Matroska doesn't know it for the first pictures after a jump.
            // FFmpeg then works it out itself when it writes: with `pts` in
            // its place the next picture could come before this one.
            let time = if packet.dts == NO_TIME {
                packet.pts
            } else {
                packet.dts
            };
            let at = rescale(time, stream.from, MICROS);
            let begins = stream.is_video && packet.flags & KEY_FRAME != 0;
            if begin.is_none() && begins {
                begin = Some(at);
            }
            if at > end {
                stream.done = true;
            } else if let Some(begin) = begin.filter(|&begin| stream.is_video || at >= begin) {
                // Every picture after the first is needed, also one that is
                // decoded before the first is shown.
                // SAFETY: the new stream lives as long as the output, which
                // may have changed its time base with the header.
                let (index, base) = unsafe { ((*stream.to).index, (*stream.to).time_base) };
                let shift = rescale(begin, MICROS, stream.from);
                for time in [&mut packet.pts, &mut packet.dts] {
                    if *time != NO_TIME {
                        *time = rescale(*time - shift, stream.from, base);
                    }
                }
                packet.duration = rescale(packet.duration, stream.from, base);
                packet.stream = index;
                packet.position = -1;
                // SAFETY: the packet's content is ours; the output takes it
                // over and leaves the packet empty.
                api.check(unsafe {
                    (api.av_interleaved_write_frame)(output.context, buffer.packet)
                })?;
            }
        }
        // SAFETY: an empty one stays empty.
        unsafe { (api.av_packet_unref)(buffer.packet) };
        if copied.iter().flatten().all(|c| c.done) {
            break;
        }
    }
    let begin = begin.ok_or(CutError::Nothing)?;
    // SAFETY: the header was written, and this is called once.
    api.check(unsafe { (api.av_write_trailer)(output.context) })?;
    Ok(Duration::from_micros(
        u64::try_from(start - begin).unwrap_or_default(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_rescaled() {
        let millis = Rational { num: 1, den: 1000 };
        let ninety = Rational {
            num: 1,
            den: 90_000,
        };
        assert_eq!(rescale(1500, millis, ninety), 135_000);
        assert_eq!(rescale(135_000, ninety, MICROS), 1_500_000);
        assert_eq!(rescale(-20, millis, MICROS), -20_000);
        assert_eq!(rescale(1, ninety, millis), 0);
        assert_eq!(rescale(89, ninety, millis), 1);
        // Long files don't overflow.
        assert_eq!(rescale(i64::MAX / 4, MICROS, MICROS), i64::MAX / 4);
    }

    #[test]
    fn the_layouts_are_ffmpegs() {
        use std::mem::offset_of;
        assert_eq!(offset_of!(FormatContext, streams), 48);
        assert_eq!(offset_of!(FormatContext, start_time), 96);
        assert_eq!(offset_of!(Stream, codec), 16);
        assert_eq!(offset_of!(Stream, time_base), 32);
        assert_eq!(offset_of!(Stream, metadata), 80);
        assert_eq!(offset_of!(Packet, flags), 40);
        assert_eq!(offset_of!(Packet, duration), 64);
    }

    #[test]
    fn a_missing_file_is_an_error() {
        let to = std::env::temp_dir().join("onyxcast-cut-test.mkv");
        let second = Duration::from_secs(1);
        let cut = cut_video(Path::new("Z:/no such file.mkv"), &to, second, second);
        assert!(cut.is_err());
        assert!(!to.exists());
    }
}
