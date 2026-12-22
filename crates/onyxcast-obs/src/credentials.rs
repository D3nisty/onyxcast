//! Secrets in the Windows Credential Manager (generic credentials of the
//! current user), e.g. stream keys, so they never land in a settings file.
//!
//! Window and OS plumbing rather than libobs, kept here so that `unsafe`
//! code stays in the engine crates (`docs/concept.md` §8.3).

use std::io;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME, GetLastError};
use windows_sys::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredEnumerateW,
    CredFree, CredReadW, CredWriteW,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// How often a change is made again that Windows lost, and how long to wait
/// before each. When several programs change credentials at once, one of the
/// changes is now and then reported as done but isn't there.
const TRIES: u32 = 8;
const RETRY_AFTER: Duration = Duration::from_millis(15);

/// Our own changes, at least, never happen at once.
static CHANGING: Mutex<()> = Mutex::new(());

/// Runs `change` until `target` holds `wanted`.
fn until_stored(
    target: &str,
    wanted: Option<&str>,
    change: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    let _changing = CHANGING.lock().unwrap_or_else(PoisonError::into_inner);
    for _ in 0..TRIES {
        change()?;
        if load_secret(target)?.as_deref() == wanted {
            return Ok(());
        }
        std::thread::sleep(RETRY_AFTER);
    }
    Err(io::Error::other(
        "the Windows Credential Manager did not keep the change",
    ))
}

/// Stores `secret` under `target` (e.g. `Onyxcast/stream-key/Default`),
/// replacing an earlier one. An empty secret deletes it.
pub fn store_secret(target: &str, secret: &str) -> io::Result<()> {
    if secret.is_empty() {
        return delete_secret(target);
    }
    until_stored(target, Some(secret), || write(target, secret))
}

fn write(target: &str, secret: &str) -> io::Result<()> {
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
    until_stored(target, None, || remove(target))
}

fn remove(target: &str) -> io::Result<()> {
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

/// The targets of the secrets stored under names that start with `prefix`
/// (which must not have a `*`), not the secrets themselves.
pub fn list_secrets(prefix: &str) -> io::Result<Vec<String>> {
    let filter = wide(&format!("{prefix}*"));
    let mut count = 0u32;
    let mut found: *mut *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: filter is NUL-terminated; count and found receive a buffer we
    // free with CredFree below.
    if unsafe { CredEnumerateW(filter.as_ptr(), 0, &mut count, &mut found) } == 0 {
        // SAFETY: no preconditions.
        return match unsafe { GetLastError() } {
            ERROR_NOT_FOUND => Ok(Vec::new()),
            _ => Err(io::Error::last_os_error()),
        };
    }
    // SAFETY: CredEnumerateW succeeded: found has count pointers to valid
    // credentials with NUL-terminated names, copied before freeing.
    let targets = unsafe {
        let targets = std::slice::from_raw_parts(found, count as usize)
            .iter()
            .filter(|c| (***c).Type == CRED_TYPE_GENERIC && !(***c).TargetName.is_null())
            .map(|c| {
                let name = (**c).TargetName;
                let len = (0..).take_while(|&i| *name.add(i) != 0).count();
                String::from_utf16_lossy(std::slice::from_raw_parts(name, len))
            })
            .collect();
        CredFree(found.cast());
        targets
    };
    Ok(targets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_by_prefix() {
        let prefix = format!("Onyxcast/test-list/{}/", std::process::id());
        assert_eq!(list_secrets(&prefix).unwrap(), Vec::<String>::new());
        for id in ["a", "b"] {
            store_secret(&format!("{prefix}{id}"), "x").unwrap();
        }
        let mut found = list_secrets(&prefix).unwrap();
        found.sort();
        assert_eq!(found, [format!("{prefix}a"), format!("{prefix}b")]);
        for target in found {
            delete_secret(&target).unwrap();
        }
        assert!(list_secrets(&prefix).unwrap().is_empty());
    }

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
