//! Secrets in the Windows Credential Manager (generic credentials of the
//! current user), e.g. stream keys, so they never land in a settings file.
//!
//! Window and OS plumbing rather than libobs, kept here so that `unsafe`
//! code stays in the engine crates (`docs/concept.md` §8.3).

use std::io;

use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME, GetLastError};
use windows_sys::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Stores `secret` under `target` (e.g. `Onyxcast/stream-key/Default`),
/// replacing an earlier one. An empty secret deletes it.
pub fn store_secret(target: &str, secret: &str) -> io::Result<()> {
    if secret.is_empty() {
        return delete_secret(target);
    }
    let mut name = wide(target);
    let mut user = wide("Onyxcast");
    let mut blob = secret.as_bytes().to_vec();
    let credential = CREDENTIALW {
        Flags: 0,
        Type: CRED_TYPE_GENERIC,
        TargetName: name.as_mut_ptr(),
        Comment: std::ptr::null_mut(),
        LastWritten: FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        },
        CredentialBlobSize: u32::try_from(blob.len()).map_err(io::Error::other)?,
        CredentialBlob: blob.as_mut_ptr(),
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        AttributeCount: 0,
        Attributes: std::ptr::null_mut(),
        TargetAlias: std::ptr::null_mut(),
        UserName: user.as_mut_ptr(),
    };
    // SAFETY: every pointer in `credential` points into buffers that live
    // until the call returns; CredWriteW copies them.
    if unsafe { CredWriteW(&credential, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The secret stored under `target`, or `None` if there is none.
pub fn load_secret(target: &str) -> io::Result<Option<String>> {
    let name = wide(target);
    let mut found: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: name is NUL-terminated; `found` receives a buffer we free
    // with CredFree below.
    if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) } == 0 {
        // SAFETY: no preconditions.
        return match unsafe { GetLastError() } {
            ERROR_NOT_FOUND => Ok(None),
            _ => Err(io::Error::last_os_error()),
        };
    }
    // SAFETY: CredReadW succeeded, so `found` is a valid credential whose
    // blob has CredentialBlobSize bytes. We copy it before freeing.
    let secret = unsafe {
        let cred = &*found;
        let bytes = if cred.CredentialBlob.is_null() {
            &[][..]
        } else {
            std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
        };
        let secret = String::from_utf8_lossy(bytes).into_owned();
        CredFree(found.cast());
        secret
    };
    Ok(Some(secret))
}

/// Deletes the secret under `target`. Deleting a missing one is fine.
pub fn delete_secret(target: &str) -> io::Result<()> {
    let name = wide(target);
    // SAFETY: name is NUL-terminated.
    if unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
        // SAFETY: no preconditions.
        if unsafe { GetLastError() } != ERROR_NOT_FOUND {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_load_delete() {
        let target = format!("Onyxcast/test/{}", std::process::id());
        assert_eq!(load_secret(&target).unwrap(), None);
        store_secret(&target, "live_abc-123").unwrap();
        assert_eq!(
            load_secret(&target).unwrap().as_deref(),
            Some("live_abc-123")
        );
        store_secret(&target, "ünïcode").unwrap();
        assert_eq!(load_secret(&target).unwrap().as_deref(), Some("ünïcode"));
        store_secret(&target, "").unwrap();
        assert_eq!(load_secret(&target).unwrap(), None);
        delete_secret(&target).unwrap();
    }
}
