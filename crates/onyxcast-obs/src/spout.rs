//! A Spout2 receiver: shows what VTube Studio (or any other Spout2 sender,
//! e.g. VSeeFace, Warudo, TouchDesigner) draws, with its transparency, on
//! the GPU — no plugin, no virtual camera, no copying through the CPU.
//!
//! Spout2 senders share a Direct3D 11 texture and announce it in shared
//! memory: the list of sender names (`SpoutSenderNames`, 256 bytes per
//! name) and, under each name, the texture's handle and size. libobs
//! opens such a handle with `gs_texture_open_shared`. The source looks the
//! sender up twice a second, so it comes back by itself when the sender
//! restarts or resizes.

use std::ffi::{CString, c_char, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use onyxcast_obs_sys as sys;

/// The libobs type id.
pub const SPOUT_SOURCE: &str = "onyxcast_spout";

/// VTube Studio's sender name; preferred when no sender is chosen.
const VTUBE_STUDIO: &str = "VTubeStudioSpout";
/// Bytes per name in the sender list.
const NAME_LEN: usize = 256;
/// How often the sender is looked up.
const CHECK: Duration = Duration::from_millis(500);

/// What a sender shares, as Spout2 lays it out (`SharedTextureInfo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SenderInfo {
    pub handle: u32,
    pub width: u32,
    pub height: u32,
    pub format: u32,
}

/// Reads the shared memory called `name`, at most `len` bytes.
fn read_shared(name: &str, len: usize) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Memory::{
        FILE_MAP_READ, MEMORY_BASIC_INFORMATION, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile,
        VirtualQuery,
    };
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: wide is a NUL-terminated UTF-16 string. The mapping and the
    // view are closed before returning; the view is read only within the
    // size VirtualQuery reports for it.
    unsafe {
        let mapping = OpenFileMappingW(FILE_MAP_READ, 0, wide.as_ptr());
        if mapping.is_null() {
            return None;
        }
        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0);
        let mut out = None;
        if !view.Value.is_null() {
            let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            let got = VirtualQuery(
                view.Value,
                &mut info,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            );
            if got != 0 {
                let n = len.min(info.RegionSize);
                let bytes = std::slice::from_raw_parts(view.Value.cast::<u8>(), n);
                out = Some(bytes.to_vec());
            }
            UnmapViewOfFile(view);
        }
        CloseHandle(mapping);
        out
    }
}

/// The names of the Spout2 senders running now.
pub fn spout_senders() -> Vec<String> {
    let Some(bytes) = read_shared("SpoutSenderNames", 256 * NAME_LEN) else {
        return Vec::new();
    };
    bytes
        .chunks(NAME_LEN)
        .map(|chunk| {
            let end = chunk.iter().position(|&b| b == 0).unwrap_or(chunk.len());
            String::from_utf8_lossy(&chunk[..end]).into_owned()
        })
        .take_while(|name| !name.is_empty())
        .collect()
}

/// What the sender `name` shares, if it runs.
pub fn spout_sender(name: &str) -> Option<SenderInfo> {
    let bytes = read_shared(name, 20)?;
    if bytes.len() < 20 {
        return None;
    }
    let word = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    let info = SenderInfo {
        handle: word(0),
        width: word(4),
        height: word(8),
        format: word(12),
    };
    (info.handle != 0 && info.width > 0 && info.height > 0).then_some(info)
}

/// The sender to show for the setting `wanted` ("" picks one).
fn pick(wanted: &str) -> Option<(String, SenderInfo)> {
    if !wanted.is_empty() {
        return spout_sender(wanted).map(|i| (wanted.to_owned(), i));
    }
    let senders = spout_senders();
    let preferred = senders
        .iter()
        .find(|s| s.as_str() == VTUBE_STUDIO)
        .or_else(|| senders.first())?;
    spout_sender(preferred).map(|i| (preferred.clone(), i))
}

// --- The source type ---------------------------------------------------------------

struct Instance {
    state: Mutex<State>,
    /// The texture's size, width in the high half; read by get_width/height.
    size: AtomicU64,
}

struct State {
    /// The chosen sender; empty picks VTube Studio or the first one.
    wanted: String,
    /// What the texture was opened from.
    opened: Option<SenderInfo>,
    texture: *mut sys::gs_texture_t,
    checked: Option<Instant>,
    /// Retry a failed handle only after it changes.
    failed: Option<u32>,
}

// SAFETY: the texture pointer is only used on the graphics thread (in
// video_render, and in destroy inside the graphics context); the mutex
// keeps those apart.
unsafe impl Send for State {}

struct Names {
    name: CString,
    sender: CString,
    sender_label: CString,
    automatic: CString,
    empty: CString,
}

/// The texts in use. libobs keeps the pointers it gets, so texts are never
/// freed: a language change leaves the old ones behind.
static TEXTS: AtomicPtr<Names> = AtomicPtr::new(std::ptr::null_mut());

fn texts() -> Option<&'static Names> {
    // SAFETY: null or a leaked box from `set_texts`, never changed or freed.
    unsafe { TEXTS.load(Ordering::Acquire).as_ref() }
}

/// The texts in the UI's language: the type's name, the setting's label and
/// the automatic choice.
pub(crate) fn set_texts(name: &str, sender_label: &str, automatic: &str) {
    let names = Box::leak(Box::new(Names {
        name: cstring(name),
        sender: cstring("sender"),
        sender_label: cstring(sender_label),
        automatic: cstring(automatic),
        empty: cstring(""),
    }));
    TEXTS.store(names, Ordering::Release);
}

/// Registers the Spout2 source type with libobs. Set its texts before.
pub(crate) fn register() {
    let id = Box::leak(cstring(SPOUT_SOURCE).into_boxed_c_str());
    let info = sys::obs_source_info {
        id: id.as_ptr(),
        type_: sys::OBS_SOURCE_TYPE_INPUT,
        output_flags: sys::OBS_SOURCE_VIDEO,
        get_name: Some(get_name),
        create: Some(create),
        destroy: Some(destroy),
        get_width: Some(get_width),
        get_height: Some(get_height),
        get_properties2: Some(get_properties),
        get_defaults2: Some(get_defaults),
        update: Some(update),
        video_render: Some(video_render),
        icon_type: sys::OBS_ICON_TYPE_CAMERA,
        ..Default::default()
    };
    // SAFETY: libobs is running (the caller's contract); info is copied.
    // The id is leaked.
    unsafe { sys::obs_register_source_s(&info, std::mem::size_of::<sys::obs_source_info>()) };
}

unsafe extern "C" fn get_name(_type_data: *mut c_void) -> *const c_char {
    texts().map_or(c"Spout".as_ptr(), |t| t.name.as_ptr())
}

unsafe extern "C" fn get_defaults(_type_data: *mut c_void, settings: *mut sys::obs_data_t) {
    // SAFETY: settings is live for the call; libobs copies the strings.
    unsafe { sys::obs_data_set_default_string(settings, c"sender".as_ptr(), c"".as_ptr()) }
}

unsafe extern "C" fn get_properties(
    _data: *mut c_void,
    _type_data: *mut c_void,
) -> *mut sys::obs_properties_t {
    let Some(names) = texts() else {
        return std::ptr::null_mut();
    };
    // SAFETY: libobs takes the new properties; the texts are never freed.
    unsafe {
        let props = sys::obs_properties_create();
        let list = sys::obs_properties_add_list(
            props,
            names.sender.as_ptr(),
            names.sender_label.as_ptr(),
            sys::OBS_COMBO_TYPE_LIST,
            sys::OBS_COMBO_FORMAT_STRING,
        );
        sys::obs_property_list_add_string(list, names.automatic.as_ptr(), names.empty.as_ptr());
        for sender in spout_senders() {
            let sender = cstring(&sender);
            sys::obs_property_list_add_string(list, sender.as_ptr(), sender.as_ptr());
        }
        props
    }
}

fn wanted(settings: *mut sys::obs_data_t) -> String {
    let key = cstring("sender");
    // SAFETY: settings is live for the callback this is called from.
    let raw = unsafe { sys::obs_data_get_string(settings, key.as_ptr()) };
    if raw.is_null() {
        return String::new();
    }
    // SAFETY: libobs returns a NUL-terminated string owned by settings.
    unsafe { std::ffi::CStr::from_ptr(raw) }
        .to_string_lossy()
        .into_owned()
}

unsafe extern "C" fn create(
    settings: *mut sys::obs_data_t,
    _source: *mut sys::obs_source_t,
) -> *mut c_void {
    let instance = Box::new(Instance {
        state: Mutex::new(State {
            wanted: wanted(settings),
            opened: None,
            texture: std::ptr::null_mut(),
            checked: None,
            failed: None,
        }),
        size: AtomicU64::new(0),
    });
    Box::into_raw(instance).cast()
}

unsafe extern "C" fn destroy(data: *mut c_void) {
    // SAFETY: made by Box::into_raw in `create`; libobs destroys it once,
    // after its last render.
    let instance = unsafe { Box::from_raw(data.cast::<Instance>()) };
    let raw = instance
        .state
        .lock()
        .map_or(std::ptr::null_mut(), |s| s.texture);
    if !raw.is_null() {
        // SAFETY: the texture was opened in the graphics context.
        unsafe {
            sys::obs_enter_graphics();
            sys::gs_texture_destroy(raw);
            sys::obs_leave_graphics();
        }
    }
}

unsafe extern "C" fn update(data: *mut c_void, settings: *mut sys::obs_data_t) {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    if let Ok(mut state) = instance.state.lock() {
        state.wanted = wanted(settings);
        // Look again at the next frame.
        state.checked = None;
    }
}

unsafe extern "C" fn get_width(data: *mut c_void) -> u32 {
    // SAFETY: data is our Instance; size is atomic.
    unsafe { ((*data.cast::<Instance>()).size.load(Ordering::Relaxed) >> 32) as u32 }
}

unsafe extern "C" fn get_height(data: *mut c_void) -> u32 {
    // SAFETY: as in get_width.
    unsafe { (*data.cast::<Instance>()).size.load(Ordering::Relaxed) as u32 }
}

unsafe extern "C" fn video_render(data: *mut c_void, _effect: *mut sys::gs_effect_t) {
    // SAFETY: data is our Instance, used shared.
    let instance = unsafe { &*data.cast::<Instance>() };
    let Ok(mut state) = instance.state.lock() else {
        return;
    };
    let now = Instant::now();
    if state.checked.is_none_or(|c| now.duration_since(c) >= CHECK) {
        state.checked = Some(now);
        let found = pick(&state.wanted).map(|(_, info)| info);
        if found != state.opened {
            // SAFETY: video_render runs in the graphics context.
            unsafe {
                if !state.texture.is_null() {
                    sys::gs_texture_destroy(state.texture);
                    state.texture = std::ptr::null_mut();
                }
            }
            state.opened = None;
            instance.size.store(0, Ordering::Relaxed);
            if let Some(info) = found
                && state.failed != Some(info.handle)
            {
                // SAFETY: as above; a handle another process shares.
                let texture = unsafe { sys::gs_texture_open_shared(info.handle) };
                if texture.is_null() {
                    state.failed = Some(info.handle);
                } else {
                    state.failed = None;
                    state.texture = texture;
                    state.opened = Some(info);
                    let size = (u64::from(info.width) << 32) | u64::from(info.height);
                    instance.size.store(size, Ordering::Relaxed);
                }
            }
        }
    }
    if !state.texture.is_null() {
        // SAFETY: in the graphics context; the texture is ours.
        unsafe { sys::obs_source_draw(state.texture, 0, 0, 0, 0, false) };
    }
}

fn cstring(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_senders_without_spout() {
        // Whatever runs on this machine, reading must not fail or hang, and
        // names never come back empty.
        assert!(spout_senders().iter().all(|s| !s.is_empty()));
        assert_eq!(spout_sender("Onyxcast test: no such sender"), None);
    }
}
