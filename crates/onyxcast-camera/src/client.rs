//! Runs a [`Session`] with a real process, on a thread of its own.
//!
//! Nothing the helper does can hold up the app: reading, writing and waiting
//! for its end happen on threads of their own, and orders are only queued.

use std::any::Any;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::session::{Effect, Note, Order, Session, View};

/// How long a helper gets to let go of its cameras once its stdin closed.
const GOODBYE: Duration = Duration::from_secs(4);

/// The helper's program and how to start it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub path: PathBuf,
    pub arguments: Vec<String>,
}

/// Ties a process to this one, so that it ends even if this one crashes.
/// What it returns is kept until the process has ended.
pub type Guard = fn(&Child) -> Option<Box<dyn Any + Send>>;

#[derive(Debug, Clone)]
pub enum Report {
    /// Something to show has changed.
    View(Arc<View>),
    Note(Note),
}

enum Input {
    Order(Order),
    Line(u64, String),
    Ended(u64),
    Quit,
}

pub struct Client {
    inputs: Sender<Input>,
    thread: Option<JoinHandle<()>>,
    running: Arc<Running>,
}

/// How many helpers haven't ended yet.
#[derive(Default)]
struct Running {
    count: Mutex<usize>,
    ended: Condvar,
}

impl Running {
    fn add(&self) {
        *self.count.lock().unwrap_or_else(PoisonError::into_inner) += 1;
    }

    fn remove(&self) {
        *self.count.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        self.ended.notify_all();
    }

    fn wait(&self, time: Duration) {
        let count = self.count.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self.ended.wait_timeout_while(count, time, |c| *c > 0);
    }
}

impl Client {
    /// Starts the thread, not the helper; that takes an [`Order::Run`].
    /// `report` is called on the thread.
    pub fn start(
        program: Program,
        guard: Guard,
        report: impl Fn(Report) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (inputs, queue) = mpsc::channel();
        let running = Arc::new(Running::default());
        let host = Host {
            program,
            guard,
            inputs: inputs.clone(),
            running: running.clone(),
            run: 0,
            helper: None,
        };
        let thread = std::thread::Builder::new()
            .name("camera".into())
            .spawn(move || host.serve(&queue, &report))?;
        Ok(Self {
            inputs,
            thread: Some(thread),
            running,
        })
    }

    pub fn order(&self, order: Order) {
        let _ = self.inputs.send(Input::Order(order));
    }

    /// Ends the helper and gives it up to `time` to let go of its cameras.
    /// Without this, dropping the client ends it in the background.
    pub fn stop(mut self, time: Duration) {
        self.quit();
        self.running.wait(time);
    }

    fn quit(&mut self) {
        let _ = self.inputs.send(Input::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.quit();
    }
}

struct Host {
    program: Program,
    guard: Guard,
    inputs: Sender<Input>,
    running: Arc<Running>,
    /// Counts the helpers started, so that late news of an old one is known.
    run: u64,
    helper: Option<Process>,
}

/// The helper that runs now.
struct Process {
    lines: Sender<String>,
    kill: Sender<bool>,
}

impl Host {
    fn serve(mut self, queue: &Receiver<Input>, report: &dyn Fn(Report)) {
        let mut session = Session::new();
        let mut shown = session.view();
        loop {
            let now = Instant::now();
            let input = match session.next() {
                Some(at) => queue.recv_timeout(at.saturating_duration_since(now)),
                None => queue.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            let now = Instant::now();
            match input {
                Ok(Input::Order(order)) => session.order(order, now),
                Ok(Input::Line(run, line)) if run == self.run => session.line(&line, now),
                Ok(Input::Ended(run)) if run == self.run => {
                    self.helper = None;
                    session.exited(now);
                }
                Ok(Input::Line(..) | Input::Ended(_)) => {}
                Ok(Input::Quit) | Err(RecvTimeoutError::Disconnected) => {
                    return self.end(false);
                }
                Err(RecvTimeoutError::Timeout) => session.tick(now),
            }
            loop {
                let effects = session.effects();
                if effects.is_empty() {
                    break;
                }
                for effect in effects {
                    match effect {
                        Effect::Start => {
                            if let Err(e) = self.start() {
                                log::warn!("can't start the camera helper: {e}");
                                session.not_started(now);
                            }
                        }
                        Effect::Send(line) => {
                            if let Some(helper) = &self.helper {
                                let _ = helper.lines.send(line);
                            }
                        }
                        Effect::Stop { kill } => self.end(kill),
                        Effect::Note(note) => report(Report::Note(note)),
                    }
                }
            }
            let view = session.view();
            if view != shown {
                shown = view;
                report(Report::View(Arc::new(shown.clone())));
            }
        }
    }

    /// Lets go of the helper, or kills it.
    fn end(&mut self, kill: bool) {
        if let Some(helper) = self.helper.take() {
            // Its lines end with this, and with them its stdin.
            let _ = helper.kill.send(kill);
        }
        self.run += 1;
    }

    fn start(&mut self) -> std::io::Result<()> {
        self.end(true);
        let mut command = Command::new(&self.program.path);
        command
            .args(&self.program.arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // The camera library looks for its parts in the current directory.
        if let Some(folder) = self.program.path.parent().filter(|f| f.is_dir()) {
            command.current_dir(folder);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn()?;
        let guard = (self.guard)(&child);
        let run = self.run;

        let mut stdin = child.stdin.take().expect("stdin is a pipe");
        let (lines, to_write) = mpsc::channel::<String>();
        let stdout = BufReader::new(child.stdout.take().expect("stdout is a pipe"));
        let (kill, asked) = mpsc::channel();
        // A thread that can't start takes its closure along: the pipes
        // close and the helper ends by itself.
        let threads = std::thread::Builder::new();
        threads.name("camera-write".into()).spawn(move || {
            for line in to_write {
                if writeln!(stdin, "{line}").is_err() {
                    break;
                }
            }
        })?;
        let inputs = self.inputs.clone();
        let threads = std::thread::Builder::new();
        threads.name("camera-read".into()).spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if inputs.send(Input::Line(run, line)).is_err() {
                    break;
                }
            }
            let _ = inputs.send(Input::Ended(run));
        })?;
        let running = self.running.clone();
        running.add();
        let threads = std::thread::Builder::new();
        let waiter = threads.name("camera-wait".into()).spawn(move || {
            wait(&mut child, &asked);
            drop(guard);
            running.remove();
        });
        if let Err(e) = waiter {
            self.running.remove();
            return Err(e);
        }
        self.helper = Some(Process { lines, kill });
        Ok(())
    }
}

/// Waits until the helper has ended, and kills it if it has to or if it
/// takes too long once it was let go.
fn wait(child: &mut Child, asked: &Receiver<bool>) {
    // An error: the helper ended by itself and nobody holds it any more.
    let kill = asked.recv().unwrap_or(true);
    let end = Instant::now() + GOODBYE;
    while !kill && Instant::now() < end {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
}
