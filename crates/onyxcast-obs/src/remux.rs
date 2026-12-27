//! Puts a recording into another container, e.g. an MKV into an MP4,
//! without encoding it again (`docs/concept.md` §5.46): libobs' own code
//! for it, as OBS' "Remux Recordings" uses.

use std::ffi::{CString, c_void};
use std::path::Path;
use std::ptr;

use onyxcast_obs_sys as sys;

/// Why no new file was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemuxError {
    /// The file can't be read, or the new one can't be written.
    Open,
    /// It broke off: a damaged file, or a full drive.
    Broken,
    /// The caller's `progress` said so.
    Cancelled,
}

struct Watcher<'a> {
    progress: &'a mut dyn FnMut(f32) -> bool,
    cancelled: bool,
}

/// Called by libobs now and then; `false` ends the job.
unsafe extern "C" fn on_progress(data: *mut c_void, percent: f32) -> bool {
    // SAFETY: `remux` passes its Watcher, which outlives the job and which
    // nothing else uses meanwhile.
    let watcher = unsafe { &mut *data.cast::<Watcher<'_>>() };
    let goes_on = (watcher.progress)((percent / 100.0).clamp(0.0, 1.0));
    watcher.cancelled |= !goes_on;
    goes_on
}

struct Job(sys::media_remux_job_t);

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: made in `remux`, destroyed once.
        unsafe { sys::media_remux_job_destroy(self.0) };
    }
}

/// Copies everything in `from` into the new file `to`, whose ending says
/// the format. `progress` gets how much is done, from 0 to 1, and ends it by
/// returning `false`. An unfinished `to` is deleted. Blocks, for long files
/// as long as copying them takes; libobs needn't run.
pub fn remux(
    from: &Path,
    to: &Path,
    progress: &mut dyn FnMut(f32) -> bool,
) -> Result<(), RemuxError> {
    let path = |path: &Path| {
        let slashed = path.to_string_lossy().replace('\\', "/");
        CString::new(slashed).map_err(|_| RemuxError::Open)
    };
    // It would be emptied before it is read.
    if from == to {
        return Err(RemuxError::Open);
    }
    let (input, output) = (path(from)?, path(to)?);
    let result = (|| {
        let mut job = ptr::null_mut();
        // SAFETY: two NUL-terminated paths and a valid out-parameter; on
        // failure libobs frees what it made.
        let made =
            unsafe { sys::media_remux_job_create(&mut job, input.as_ptr(), output.as_ptr()) };
        if !made || job.is_null() {
            return Err(RemuxError::Open);
        }
        let job = Job(job);
        let mut watcher = Watcher {
            progress,
            cancelled: false,
        };
        // SAFETY: the job lives, and libobs only calls `on_progress` with
        // the watcher during this call.
        let done = unsafe {
            sys::media_remux_job_process(job.0, Some(on_progress), (&raw mut watcher).cast())
        };
        match (done, watcher.cancelled) {
            (_, true) => Err(RemuxError::Cancelled),
            (true, false) => Ok(()),
            (false, false) => Err(RemuxError::Broken),
        }
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(to);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_is_an_error() {
        let to = std::env::temp_dir().join(format!("onyxcast-remux-{}.mp4", std::process::id()));
        let mut progress = |_| true;
        let result = remux(Path::new("Z:/no such file.mkv"), &to, &mut progress);
        assert_eq!(result, Err(RemuxError::Open));
        assert!(!to.exists());
        assert_eq!(remux(&to, &to, &mut progress), Err(RemuxError::Open));
    }
}
