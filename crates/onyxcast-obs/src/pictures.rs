//! Keeps pictures away from libobs that would hang it. It tries a GIF it
//! can't make sense of again and again, for ever: the program would freeze
//! as soon as such a file is chosen, and again at each start, as the scene
//! collection names it. Everything that gives a source its settings asks
//! here first; the file is taken out of them, and
//! [`Context::take_picture_problems`] tells the app to say so.
//!
//! A file that changes on the disk while it is shown doesn't come this way;
//! [`crate::picture_loads`] looks after those.

use std::ffi::CStr;
use std::ptr::NonNull;
use std::sync::Mutex;

use onyxcast_obs_sys as sys;

use crate::Source;
use crate::context::Context;
use crate::data::Data;
use crate::image_transition::{IMAGE_TRANSITION, gif_file, is_gif};

/// A picture that isn't shown as the user expects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PictureProblem {
    /// The GIF is damaged and was taken out of the source's settings.
    Damaged(String),
    /// An animated WebP: libobs shows nothing of it.
    AnimatedWebp(String),
}

static PROBLEMS: Mutex<Vec<PictureProblem>> = Mutex::new(Vec::new());

/// Told when there is a new problem.
static WAKE: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);

fn tell(problem: PictureProblem) {
    log::warn!("a picture can't be shown as it is: {problem:?}");
    let mut problems = PROBLEMS.lock().unwrap_or_else(|e| e.into_inner());
    if !problems.contains(&problem) {
        problems.push(problem);
        drop(problems);
        if let Some(wake) = &*WAKE.lock().unwrap_or_else(|e| e.into_inner()) {
            wake();
        }
    }
}

/// Whether `file` is a damaged GIF; if so, that is told.
pub(crate) fn refuse_damaged(file: &str) -> bool {
    let damaged = is_damaged(file);
    if damaged {
        tell(PictureProblem::Damaged(file.to_owned()));
    }
    damaged
}

impl Context {
    /// The pictures that turned out to be a problem since the last call.
    pub fn take_picture_problems(&self) -> Vec<PictureProblem> {
        std::mem::take(&mut PROBLEMS.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Has `wake` called when a problem comes up, on any thread, also one of
    /// libobs's: it must return at once. `None` ends it.
    pub fn on_picture_problem(&self, wake: Option<Box<dyn Fn() + Send>>) {
        *WAKE.lock().unwrap_or_else(|e| e.into_inner()) = wake;
    }
}

/// The setting that names the picture libobs loads for a source or filter
/// of this type (with or without its version).
fn picture_key(id: &str) -> Option<&'static CStr> {
    match id {
        "image_source" | IMAGE_TRANSITION => Some(c"file"),
        _ if id.starts_with("mask_filter") || id.starts_with("clut_filter") => Some(c"image_path"),
        _ => None,
    }
}

/// Whether `file` is a GIF that is there and that libobs can't load.
fn is_damaged(file: &str) -> bool {
    is_gif(file) && std::fs::File::open(file).is_ok() && gif_file(file).is_none()
}

/// Whether `file` is a WebP that says it is animated.
fn is_animated_webp(file: &str) -> bool {
    use std::io::Read as _;
    let mut head = [0; 21];
    std::fs::File::open(file).is_ok_and(|mut f| f.read_exact(&mut head).is_ok())
        && says_animated(&head)
}

/// The same for the first bytes of a file: a WebP with an extended header
/// whose animation flag is set.
fn says_animated(head: &[u8; 21]) -> bool {
    &head[..4] == b"RIFF" && &head[8..16] == b"WEBPVP8X" && head[20] & 2 != 0
}

/// The first damaged GIF of a slide show's entry, a file or a folder.
fn damaged_slide(entry: &str) -> Option<String> {
    if is_damaged(entry) {
        return Some(entry.to_owned());
    }
    let folder = std::fs::read_dir(entry).ok()?;
    (folder.filter_map(Result::ok))
        .map(|e| e.path().to_string_lossy().into_owned())
        .find(|file| is_damaged(file))
}

/// The settings to use for a slide show instead of `settings`: without the
/// entries that libobs can't load. A folder with such a picture goes as a
/// whole, as libobs would show all of it.
fn checked_slides(settings: &Data) -> Option<Data> {
    // SAFETY: the settings are live, the key is a C string.
    let slides = unsafe { crate::properties::list_items(settings.as_ptr(), c"files") };
    let all = slides.len();
    let fine: Vec<Data> = (slides.into_iter())
        .filter(|(entry, _)| match damaged_slide(entry) {
            Some(file) => {
                tell(PictureProblem::Damaged(file));
                false
            }
            None => true,
        })
        .map(|(_, item)| item)
        .collect();
    if fine.len() == all {
        return None;
    }
    let clean = Data::new();
    // SAFETY: both objects are live; libobs copies the settings.
    unsafe { sys::obs_data_apply(clean.as_ptr(), settings.as_ptr()) };
    Some(clean.set_list("files", &fine))
}

/// The settings to use instead of `settings` for a source of type `id`;
/// `None` if they are fine. `now` is the file the source has already.
pub(crate) fn checked(id: &str, settings: &Data, now: &str) -> Option<Data> {
    if id.starts_with("slideshow") {
        return checked_slides(settings);
    }
    let key = picture_key(id)?;
    // SAFETY: the settings are live, the key is a C string.
    let file = unsafe { text(settings.as_ptr(), key) };
    if file.is_empty() {
        return None;
    }
    if file != now && is_animated_webp(&file) {
        tell(PictureProblem::AnimatedWebp(file.clone()));
    }
    // The transition looks at its GIFs itself and says so in its settings.
    if id == IMAGE_TRANSITION || !is_damaged(&file) {
        return None;
    }
    tell(PictureProblem::Damaged(file));
    let clean = Data::new();
    // SAFETY: both objects are live; libobs copies the settings and strings.
    unsafe {
        sys::obs_data_apply(clean.as_ptr(), settings.as_ptr());
        sys::obs_data_set_string(clean.as_ptr(), key.as_ptr(), c"".as_ptr());
    }
    Some(clean)
}

/// [`checked`] for changes to `source`.
pub(crate) fn checked_update(source: &Source, changes: &Data) -> Option<Data> {
    let id = source.type_id();
    if id.starts_with("slideshow") {
        return checked_slides(changes);
    }
    let key = picture_key(&id)?;
    checked(&id, changes, &source.setting_string(&key.to_string_lossy()))
}

/// Takes damaged pictures out of saved sources and their filters, in place.
/// To be called for all that libobs is going to load.
///
/// # Safety
/// `sources` must be a live array that nothing else uses meanwhile.
pub(crate) unsafe fn clean_saved(sources: *mut sys::obs_data_array_t) {
    // SAFETY: per the contract. Items and settings are new references
    // (or null), released by `Data`; the filters' array is released here.
    unsafe {
        for i in 0..sys::obs_data_array_count(sources) {
            let Some(source) = NonNull::new(sys::obs_data_array_item(sources, i)) else {
                continue;
            };
            let source = Data::from_owned(source);
            let filters = sys::obs_data_get_array(source.as_ptr(), c"filters".as_ptr());
            if !filters.is_null() {
                clean_saved(filters);
                sys::obs_data_array_release(filters);
            }
            let id = text(source.as_ptr(), c"id");
            #[cfg(target_os = "macos")]
            crate::mac::browser::prepare(&id);
            let Some(key) = picture_key(&id) else {
                continue;
            };
            let settings = sys::obs_data_get_obj(source.as_ptr(), c"settings".as_ptr());
            let Some(settings) = NonNull::new(settings).map(Data::from_owned) else {
                continue;
            };
            let file = text(settings.as_ptr(), key);
            if is_damaged(&file) {
                sys::obs_data_set_string(settings.as_ptr(), key.as_ptr(), c"".as_ptr());
                tell(PictureProblem::Damaged(file));
            }
        }
    }
}

/// A text of a settings object; "" if there is none.
///
/// # Safety
/// `data` must be live.
unsafe fn text(data: *mut sys::obs_data_t, key: &CStr) -> String {
    // SAFETY: per the contract; the string is copied at once.
    unsafe { crate::objects::owned_str(sys::obs_data_get_string(data, key.as_ptr())) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_an_animated_webp() {
        let head = |kind: &[u8; 4], flags: u8| {
            let mut head = *b"RIFF\0\0\0\0WEBP    \x0a\0\0\0\0";
            head[12..16].copy_from_slice(kind);
            head[20] = flags;
            says_animated(&head)
        };
        assert!(head(b"VP8X", 0x02));
        assert!(head(b"VP8X", 0x12));
        // See-through, but still; and the simple kinds, without flags.
        assert!(!head(b"VP8X", 0x10));
        assert!(!head(b"VP8L", 0x02));
        assert!(!head(b"VP8 ", 0x02));
    }

    #[test]
    fn damaged_gifs_are_taken_out() {
        let dir = std::env::temp_dir().join(format!("onyxcast-pictures-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = |name: &str| dir.join(name).to_string_lossy().replace('\\', "/");
        let damaged = path("damaged.GIF");
        std::fs::write(&damaged, b"GIF89a and no more").unwrap();
        std::fs::write(path("other.png"), b"GIF89a and no more").unwrap();
        let taken = |id: &str, key: &str, file: &str| {
            let settings = Data::new().set_string(key, file).set_int("kept", 7);
            checked(id, &settings, "").map(|d| d.to_json())
        };
        for (id, key) in [
            ("image_source", "file"),
            ("mask_filter_v2", "image_path"),
            ("clut_filter", "image_path"),
        ] {
            let clean = taken(id, key, &damaged).unwrap();
            assert!(clean.contains("\"kept\":7"), "{clean}");
            assert!(!clean.contains("damaged"), "{clean}");
            assert_eq!(taken(id, key, &path("other.png")), None);
            assert_eq!(taken(id, key, &path("missing.gif")), None);
            assert_eq!(taken(id, key, ""), None);
        }
        assert_eq!(taken("ffmpeg_source", "file", &damaged), None);
        let slides = |files: &[&str]| {
            let files: Vec<Data> = (files.iter())
                .map(|f| Data::new().set_string("value", f))
                .collect();
            let settings = Data::new().set_int("kept", 7).set_list("files", &files);
            checked("slideshow_v2", &settings, "").map(|d| d.to_json())
        };
        let (fine, folder) = (path("other.png"), dir.to_string_lossy().into_owned());
        assert_eq!(slides(&[]), None);
        assert_eq!(slides(&[&fine, &path("missing.gif")]), None);
        let clean = slides(&[&damaged, &fine, &folder]).unwrap();
        assert!(clean.contains("\"kept\":7"), "{clean}");
        assert_eq!(clean.matches("\"value\"").count(), 1, "{clean}");
        assert!(clean.contains("other.png"), "{clean}");
        assert_eq!(taken(IMAGE_TRANSITION, "file", &damaged), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
