//! Helper programs that must not outlive Onyxcast.

use std::process::Child;

/// A job that ends its process when it is dropped, and so also when
/// Onyxcast ends in any way, a crash included.
#[derive(Debug)]
pub struct ChildGuard {
    #[cfg(windows)]
    _job: std::os::windows::io::OwnedHandle,
}

impl ChildGuard {
    #[cfg(windows)]
    pub fn new(child: &Child) -> std::io::Result<Self> {
        use std::io::Error;
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };

        // SAFETY: no name and no security attributes; the handle is owned
        // by `job` from here on, which closes it.
        let job = unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return Err(Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(job)
        };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: both handles are open, and the pointer and size are those
        // of the structure this information class takes.
        let done = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ) != 0
                && AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) != 0
        };
        if done {
            Ok(Self { _job: job })
        } else {
            Err(Error::last_os_error())
        }
    }

    #[cfg(not(windows))]
    pub fn new(_: &Child) -> std::io::Result<Self> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    use super::*;

    #[test]
    fn the_process_ends_with_its_guard() {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // Waits for input that never comes.
        let mut child = Command::new("cmd.exe")
            .arg("/k")
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let guard = ChildGuard::new(&child).unwrap();
        assert!(child.try_wait().unwrap().is_none());
        drop(guard);
        assert_eq!(child.wait().unwrap().code(), Some(0));
    }
}
