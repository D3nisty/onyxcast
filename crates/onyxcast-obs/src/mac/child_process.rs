//! Helper programs that must not outlive Onyxcast (`../child_process.rs`),
//! for macOS, which can't tie two processes together: a shell waits for the
//! end of a pipe that only Onyxcast holds, and then ends the program.

use std::process::{Child, Command, Stdio};

/// Ends its process when it is dropped, and so also when Onyxcast ends in
/// any way, a crash included.
#[derive(Debug)]
pub struct ChildGuard {
    watcher: Child,
}

/// `$1` is the program's process, `$2` ours. The number may be another
/// program's by now, so it is only ended if it is still our child, or if it
/// was and we are gone (then it belongs to process 1).
const WATCH: &str = r#"read -r _
parent=$(ps -o ppid= -p "$1" | tr -d ' ')
if [ "$parent" = "$2" ] || [ "$parent" = 1 ]; then kill -9 "$1"; fi"#;

impl ChildGuard {
    pub fn new(child: &Child) -> std::io::Result<Self> {
        let watcher = Command::new("/bin/sh")
            .args(["-c", WATCH, "sh"])
            .args([child.id().to_string(), std::process::id().to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self { watcher })
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        // Its end is what the shell waits for.
        drop(self.watcher.stdin.take());
        let _ = self.watcher.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_process_ends_with_its_guard() {
        let mut child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let guard = ChildGuard::new(&child).unwrap();
        assert!(child.try_wait().unwrap().is_none());
        drop(guard);
        assert!(!child.wait().unwrap().success());
    }
}
