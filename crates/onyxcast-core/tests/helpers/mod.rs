//! libobs starts its muxer and looks for NVENC with programs in the running
//! one's folder; a test program lives elsewhere.

use onyxcast_obs::RuntimePaths;

/// Puts them next to this one.
pub fn stage() {
    // On a Mac this links them already, and there is no NVENC to look for.
    let runtime = RuntimePaths::dev();
    if cfg!(windows) {
        for helper in ["obs-ffmpeg-mux.exe", "obs-nvenc-test.exe"] {
            let target = std::env::current_exe().unwrap().with_file_name(helper);
            if !target.is_file() {
                std::fs::copy(runtime.bin_dir.join(helper), &target).unwrap();
            }
        }
    }
}
