//! Deleting files so that they can still be brought back.

use std::path::Path;

use objc2_foundation::{NSFileManager, NSURL};

/// Moves a file to the Trash. Returns whether it is gone. Can take a moment.
pub fn move_to_recycle_bin(file: &Path) -> bool {
    if !file.is_absolute() {
        return false;
    }
    let Some(url) = NSURL::from_file_path(file) else {
        return false;
    };
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, None)
        .inspect_err(|err| log::warn!("not moved to the Trash: {err}"))
        .is_ok()
}
