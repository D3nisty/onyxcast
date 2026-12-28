//! One Onyxcast per settings folder (`../instance.rs`), for macOS: a locked
//! file claims it, and a second start reaches the running one through a
//! socket. Both are in the user's own folder for temporary files.

use std::fs::{File, TryLockError};
use std::io;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use objc2_app_kit::{NSApplicationActivationOptions, NSWorkspace};

/// Held while this process is the one Onyxcast for its settings folder;
/// dropping it lets the next start run.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
}

/// The name for the settings folder `key`: the same for any spelling of the
/// path's case, as the file system has it.
pub fn instance_name(key: &str) -> String {
    // FNV-1a: stable across builds, unlike `DefaultHasher`.
    let hash = (key.to_lowercase().bytes()).fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("Onyxcast-{hash:016x}")
}

/// Where the lock or the socket for `name` is.
fn place(name: &str, ending: &str) -> PathBuf {
    // `name` may be Windows' `Local\Onyxcast`.
    let name = name.replace(['\\', '/'], "-");
    std::env::temp_dir().join(format!("{name}.{ending}"))
}

fn lock_file(name: &str) -> io::Result<File> {
    (File::options().create(true).truncate(false).write(true)).open(place(name, "lock"))
}

/// Claims the single instance named `name` ([`instance_name`]): the lock,
/// or `None` if another process holds it.
pub fn claim_instance(name: &str) -> io::Result<Option<InstanceLock>> {
    let file = lock_file(name)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(InstanceLock { _file: file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

/// Shows other programs that some Onyxcast runs, whatever its settings
/// folder. Until the result is dropped; several processes can hold it at
/// once.
pub fn mark_running(name: &str) -> io::Result<InstanceLock> {
    let file = lock_file(name)?;
    file.try_lock_shared()?;
    Ok(InstanceLock { _file: file })
}

/// Calls `f` on a thread of its own whenever the app is started again while
/// this process holds the lock `name`, until the process ends.
pub fn on_second_start(name: &str, f: impl Fn() + Send + 'static) -> io::Result<()> {
    let socket = place(name, "sock");
    // One that a crash left behind.
    match std::fs::remove_file(&socket) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    let listener = UnixListener::bind(&socket)?;
    std::thread::Builder::new()
        .name("second start".into())
        .spawn(move || {
            for start in listener.incoming() {
                match start {
                    Ok(_) => f(),
                    Err(err) => {
                        log::warn!("a second start will not bring this one forward: {err}");
                        break;
                    }
                }
            }
        })?;
    Ok(())
}

/// Asks the running instance `name` to show its window
/// ([`on_second_start`]). Whether the instance listens.
pub fn ask_running_instance(name: &str) -> bool {
    UnixStream::connect(place(name, "sock")).is_ok()
}

/// Brings another process of the same program to the front. Whether there is
/// one. macOS brings all its windows, so `_titles` doesn't matter.
pub fn bring_instance_forward(_titles: &[&str]) -> bool {
    let own = std::env::current_exe().ok();
    let Some(own) = own.as_deref().and_then(|p| p.file_name()) else {
        return false;
    };
    let apps = NSWorkspace::sharedWorkspace()
        .runningApplications()
        .to_vec();
    let other = apps.iter().find(|app| {
        let program = app.executableURL().and_then(|url| url.to_file_path());
        app.processIdentifier().unsigned_abs() != std::process::id()
            && program.is_some_and(|p| p.file_name() == Some(own))
    });
    other.is_some_and(|app| {
        app.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_settings_folder() {
        let a = instance_name(r"/Users/a/Library/Application Support/Onyxcast");
        assert!(a.starts_with("Onyxcast-"));
        assert_eq!(a.len(), "Onyxcast-".len() + 16);
        // Paths ignore case, unless the disk was set up otherwise.
        assert_eq!(
            a,
            instance_name(r"/users/A/library/application support/ONYXCAST")
        );
        // Another folder (a sandbox, a portable copy) is another instance.
        assert_ne!(a, instance_name(r"/tmp/sandbox/Onyxcast"));
    }

    #[test]
    fn a_second_start_reaches_the_first() {
        let name = instance_name(&format!("onyxcast-second-{}", std::process::id()));
        assert!(!ask_running_instance(&name));
        let (sender, asked) = std::sync::mpsc::channel();
        on_second_start(&name, move || {
            let _ = sender.send(());
        })
        .unwrap();
        for _ in 0..2 {
            assert!(ask_running_instance(&name));
            let wait = std::time::Duration::from_secs(5);
            assert!(asked.recv_timeout(wait).is_ok());
        }
        assert!(asked.try_recv().is_err());
    }

    #[test]
    fn a_mark_stays_while_anybody_holds_it() {
        let name = instance_name(&format!("onyxcast-mark-{}", std::process::id()));
        let first = mark_running(&name).unwrap();
        let second = mark_running(&name).unwrap();
        drop(first);
        assert!(claim_instance(&name).unwrap().is_none());
        drop(second);
        assert!(claim_instance(&name).unwrap().is_some());
    }

    #[test]
    fn a_second_claim_is_refused_until_the_first_is_dropped() {
        let name = instance_name(&format!("onyxcast-test-{}", std::process::id()));
        let first = claim_instance(&name).unwrap();
        assert!(first.is_some());
        assert!(claim_instance(&name).unwrap().is_none());
        drop(first);
        assert!(claim_instance(&name).unwrap().is_some());
    }
}
