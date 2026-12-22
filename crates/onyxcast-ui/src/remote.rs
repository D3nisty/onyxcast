//! Remote control (`docs/concept.md` §5.25): runs the server that Stream
//! Decks and other programs for OBS talk to, and its settings page.
//!
//! The server (`onyxcast-remote`) lives on its own worker thread, since
//! starting and stopping it take a moment; without the feature there is no
//! thread at all. A client's actions go to the core on the client's own
//! thread. Only what the UI owns (studio mode, profiles, collections,
//! hotkeys) takes a turn on the UI thread first.

use std::cell::{Cell, RefCell};
use std::net::UdpSocket;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use onyxcast_core::{Command, CommandSender, HotkeyAction, Profiles, RemoteSettings};
use onyxcast_i18n::{tr, trn};
use onyxcast_remote::{
    Action, App, Config, Failure, Monitor, Reply, Server, Sink, StartError, status,
};
use slint::ComponentHandle;

use crate::hotkeys::Binding;
use crate::{SettingsWindow, Shell, defer, settings_window};

/// Where the password is in the Credential Manager.
const PASSWORD: &str = "Onyxcast/remote-control";

/// The lowest port to choose; Windows programs share the ones below.
const PORT_MIN: u16 = 1024;

/// How long a client waits for the UI thread.
const UI_TIMEOUT: Duration = Duration::from_secs(10);

/// How the server is doing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Status {
    #[default]
    Off,
    Starting,
    On {
        clients: usize,
    },
    /// Why it isn't running.
    Failed(String),
}

#[derive(Default)]
pub(crate) struct Remote {
    worker: RefCell<Option<Worker>>,
    /// Counts the changes, so a late report of an earlier server is ignored.
    run: Cell<u64>,
    status: RefCell<Status>,
}

struct Worker {
    /// Dropped to stop.
    jobs: Option<Sender<Job>>,
    thread: Option<JoinHandle<()>>,
}

/// A server to start, instead of the one running.
struct Job {
    run: u64,
    config: Config,
}

// --- The server -------------------------------------------------------------------

/// Starts the server if the settings want it; restarts it with changed ones.
pub(crate) fn update(shell: &Shell) {
    let remote = &shell.remote;
    let run = remote.run.get() + 1;
    remote.run.set(run);
    let settings = shell.settings.borrow().remote.clone();
    let end = |status| {
        if let Some(worker) = &mut *remote.worker.borrow_mut() {
            worker.jobs = None;
        }
        status
    };
    let status = if !settings.enabled {
        end(Status::Off)
    } else {
        match password_or_new() {
            Ok(password) => {
                let config = Config {
                    port: settings.port,
                    network: settings.local_network,
                    password,
                };
                send_job(shell, Job { run, config })
            }
            Err(why) => end(Status::Failed(why)),
        }
    };
    set_status(shell, status);
}

fn send_job(shell: &Shell, job: Job) -> Status {
    let mut slot = shell.remote.worker.borrow_mut();
    if let Some(jobs) = slot.as_ref().and_then(|w| w.jobs.as_ref()) {
        let _ = jobs.send(job);
        return Status::Starting;
    }
    // One just switched off still has the port for a moment.
    let before = slot.take().and_then(|w| w.thread);
    let (jobs, inbox) = mpsc::channel();
    let _ = jobs.send(job);
    let host = Host {
        commands: shell.commands.clone(),
        profiles: shell.profiles.clone(),
    };
    let spawned = std::thread::Builder::new()
        .name("remote-control".into())
        .spawn(move || work(&inbox, before, &host));
    match spawned {
        Ok(thread) => {
            *slot = Some(Worker {
                jobs: Some(jobs),
                thread: Some(thread),
            });
            Status::Starting
        }
        Err(err) => Status::Failed(tr!("Remote control could not start: {0}", err)),
    }
}

/// The worker thread: has the server until the jobs end.
fn work(jobs: &Receiver<Job>, before: Option<JoinHandle<()>>, host: &Host) {
    if let Some(before) = before {
        let _ = before.join();
    }
    let mut server = None;
    while let Ok(mut job) = jobs.recv() {
        // Only the last change counts.
        while let Ok(later) = jobs.try_recv() {
            job = later;
        }
        drop(server.take());
        let (run, port) = (job.run, job.config.port);
        let client = Client {
            run,
            host: host.clone(),
        };
        let started = Server::start(job.config, Arc::new(client));
        let problem = started.as_ref().err().map(|err| {
            log::warn!("remote control could not start on port {port}: {err:?}");
            problem(err, port)
        });
        server = started.ok();
        report(run, move |shell| match problem {
            Some(why) => {
                shell.notice(&why);
                set_status(shell, Status::Failed(why));
            }
            // A client may have been quicker than this report.
            None if matches!(*shell.remote.status.borrow(), Status::On { .. }) => {}
            None => set_status(shell, Status::On { clients: 0 }),
        });
    }
}

/// Runs `f` on the UI thread, unless another server has replaced `run`.
fn report(run: u64, f: impl FnOnce(&Shell) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(shell) = crate::current_shell()
            && shell.remote.run.get() == run
        {
            f(&shell);
        }
    });
}

fn problem(err: &StartError, port: u16) -> String {
    match err {
        StartError::PortTaken => tr!(
            "Remote control is not running: another program uses port {0}. It may be OBS, whose WebSocket server has the same port. Close it, or choose another port here and in your remote.",
            port
        ),
        StartError::NoAccess => tr!(
            "Remote control is not running: Windows doesn't allow port {0}. Choose another one.",
            port
        ),
        StartError::Io(err) => tr!("Remote control could not start: {0}", err),
    }
}

/// Ends every connection, before the core stops.
pub(crate) fn stop(shell: &Shell) {
    shell.remote.run.set(shell.remote.run.get() + 1);
    let worker = shell.remote.worker.borrow_mut().take();
    if let Some(mut worker) = worker {
        worker.jobs = None;
        if let Some(thread) = worker.thread.take() {
            let _ = thread.join();
        }
    }
}

// --- The password -----------------------------------------------------------------

fn password() -> Result<Option<String>, String> {
    onyxcast_core::load_secret(PASSWORD).map_err(|err| {
        tr!(
            "The password could not be read from the Windows Credential Manager: {0}",
            err
        )
    })
}

/// Makes a password and stores it; one from before stops working.
fn new_password() -> Result<String, String> {
    let Some(password) = onyxcast_remote::new_password() else {
        return Err(tr!("The password could not be created").into());
    };
    match onyxcast_core::store_secret(PASSWORD, &password) {
        Ok(()) => Ok(password),
        Err(err) => Err(tr!(
            "The password could not be saved in the Windows Credential Manager: {0}",
            err
        )),
    }
}

/// Only a missing password is made anew, not one that can't be read now:
/// the clients have it.
fn password_or_new() -> Result<String, String> {
    password()?.map_or_else(new_password, Ok)
}

// --- What clients do ----------------------------------------------------------------

#[derive(Clone)]
struct Host {
    commands: CommandSender,
    profiles: Profiles,
}

/// The app as one server sees it.
struct Client {
    run: u64,
    host: Host,
}

impl App for Client {
    fn watch(&self, sink: Sink) -> Result<(), Failure> {
        let profiles = self.host.profiles.clone();
        // The files are listed again only when the profile changes: adding
        // and deleting one switch too.
        let known = Mutex::new((String::new(), Vec::new()));
        let with_profiles = move |mut state: onyxcast_remote::State| {
            let mut known = known.lock().unwrap_or_else(PoisonError::into_inner);
            if known.1.is_empty() || known.0 != state.profile {
                *known = (state.profile.clone(), profiles.list());
            }
            state.profiles.clone_from(&known.1);
            drop(known);
            sink(state);
        };
        self.host.commands.watch(self.run, Arc::new(with_profiles))
    }

    fn unwatch(&self) {
        self.host.commands.unwatch(self.run);
    }

    fn act(&self, action: Action) -> Result<Reply, Failure> {
        let done = match action {
            Action::SetStudioMode(on) => on_ui(move |shell| {
                crate::set_studio_mode(shell, on);
                Ok(())
            }),
            Action::SwitchProfile(name) => on_ui(move |shell| {
                settings_window::choose_profile(shell, &name);
                Ok(())
            }),
            Action::SwitchCollection(name) => on_ui(move |shell| {
                shell.commands.send(Command::SwitchCollection(name));
                Ok(())
            }),
            Action::CreateCollection(name) => on_ui(move |shell| {
                settings_window::new_collection(shell, name.trim())
                    .map_err(|why| Failure::new(status::RESOURCE_CREATION_FAILED, why))
            }),
            Action::Hotkeys => return on_ui(|shell| Ok(Reply::Names(hotkey_names(shell)))),
            Action::TriggerHotkey(name) => on_ui(move |shell| trigger(shell, &name)),
            Action::Monitors => return Ok(Reply::Monitors(monitors())),
            other => return self.host.commands.act(other),
        };
        done?;
        // The command the UI just sent is through once this returns.
        self.host.commands.act(Action::Sync)
    }

    fn version(&self) -> String {
        onyxcast_core::libobs_version().into()
    }

    fn clients_changed(&self, clients: usize) {
        report(self.run, move |shell| {
            set_status(shell, Status::On { clients });
        });
    }
}

/// Runs `f` on the UI thread and waits for it.
fn on_ui<T: Send + 'static>(
    f: impl FnOnce(&Shell) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let (reply, answer) = mpsc::channel();
    let sent = slint::invoke_from_event_loop(move || {
        if let Some(shell) = crate::current_shell() {
            let _ = reply.send(f(&shell));
        }
    });
    sent.map_err(|_| Failure::not_ready())?;
    match answer.recv_timeout(UI_TIMEOUT) {
        Ok(result) => result,
        Err(RecvTimeoutError::Disconnected) => Err(Failure::not_ready()),
        Err(RecvTimeoutError::Timeout) => Err(Failure::new(
            status::REQUEST_PROCESSING_FAILED,
            "Onyxcast did not answer in time.",
        )),
    }
}

fn hotkey_names(shell: &Shell) -> Vec<String> {
    let all = crate::hotkeys::named(shell);
    all.into_iter().map(|(name, _)| name).collect()
}

fn trigger(shell: &Shell, name: &str) -> Result<(), Failure> {
    let mut all = crate::hotkeys::named(shell).into_iter();
    let Some((_, binding)) = all.find(|(n, _)| n == name) else {
        return Err(Failure::new(
            status::RESOURCE_NOT_FOUND,
            "No hotkey has this name.",
        ));
    };
    // Its first start installs it, and Windows asks for that on the PC.
    if binding == Binding::Action(HotkeyAction::ToggleVirtualCamera)
        && !shell.main.global::<crate::App>().get_vcam_installed()
    {
        return Err(Failure::new(
            status::CANNOT_ACT,
            "The virtual camera has to be installed in Onyxcast first.",
        ));
    }
    crate::hotkeys::run(shell, &binding);
    Ok(())
}

fn monitors() -> Vec<Monitor> {
    onyxcast_core::monitors()
        .into_iter()
        .map(|m| {
            let (left, top, right, bottom) = m.rect;
            Monitor {
                name: m.name,
                x: left,
                y: top,
                width: u32::try_from(right - left).unwrap_or(0),
                height: u32::try_from(bottom - top).unwrap_or(0),
            }
        })
        .collect()
}

// --- The settings page --------------------------------------------------------------

/// The page's callbacks; everything on it applies at once.
pub(crate) fn connect(window: &SettingsWindow) {
    window.on_remote_toggled(|on| defer(move |shell| change(shell, |s| s.enabled = on)));
    window.on_remote_restart(|| defer(update));
    window.on_choose_remote_access(|access| {
        let network = access == "network";
        defer(move |shell| change(shell, |s| s.local_network = network));
    });
    window.on_apply_remote_port(|text| {
        defer(move |shell| match parse_port(&text) {
            Ok(port) => {
                set_port(shell, port);
                settings_window::say_in(shell, &tr!("Remote control uses port {0}", port), false);
            }
            Err(why) => settings_window::say_in(shell, &why, true),
        });
    });
    window.on_remote_show_password(|show| {
        defer(move |shell| {
            settings_window::with_window(shell, |w| show_password(w, show));
        });
    });
    window.on_remote_copy_password(|| {
        defer(|shell| match password() {
            Ok(password) => {
                let password = password.unwrap_or_default();
                settings_window::with_window(shell, |w| w.invoke_copy_text(password.into()));
                settings_window::say_in(shell, tr!("Password copied"), false);
            }
            Err(why) => settings_window::say_in(shell, &why, true),
        });
    });
    window.on_remote_new_password(|| {
        defer(|shell| {
            crate::confirm::ask(
                shell,
                tr!("New password"),
                tr!("Create a new password for remote control? Programs that use the old one can't connect until you give them the new one."),
                crate::confirm::Kind::Acts(tr!("Create")),
                renew_password,
            );
        });
    });
}

pub(crate) fn parse_port(text: &str) -> Result<u16, String> {
    (text.trim().parse::<u16>().ok())
        .filter(|port| *port >= PORT_MIN)
        .ok_or_else(|| {
            tr!(
                "The port must be a number from {0} to {1}",
                PORT_MIN,
                u16::MAX
            )
        })
}

/// Also when the window is saved: a port typed there without Apply counts.
pub(crate) fn set_port(shell: &Shell, port: u16) {
    change(shell, |s| s.port = port);
}

/// Changes the settings, saves them and lets the server follow.
fn change(shell: &Shell, set: impl FnOnce(&mut RemoteSettings)) {
    let mut settings = shell.settings.borrow().remote.clone();
    set(&mut settings);
    if shell.settings.borrow().remote == settings {
        return;
    }
    shell.settings.borrow_mut().remote = settings;
    shell.save_settings();
    update(shell);
    // The first start made a password.
    settings_window::with_window(shell, fill_password);
}

fn renew_password(shell: &Shell) {
    match new_password() {
        Ok(_) => {
            if shell.settings.borrow().remote.enabled {
                update(shell);
            }
            settings_window::with_window(shell, fill_password);
            settings_window::say_in(shell, tr!("New password created"), false);
        }
        Err(why) => settings_window::say_in(shell, &why, true),
    }
}

/// Fills the page when the window opens, with the password hidden.
pub(crate) fn fill(shell: &Shell, w: &SettingsWindow) {
    let settings = shell.settings.borrow().remote.clone();
    w.set_remote_enabled(settings.enabled);
    w.set_remote_port(settings.port.to_string().into());
    let access = if settings.local_network {
        "network"
    } else {
        "pc"
    };
    w.set_remote_access(access.into());
    show_password(w, false);
    fill_status(shell, w);
}

/// The settings window closes.
pub(crate) fn hide_password(w: &SettingsWindow) {
    w.set_remote_password_shown(false);
    w.set_remote_password("".into());
}

fn show_password(w: &SettingsWindow, show: bool) {
    w.set_remote_password_shown(show);
    fill_password(w);
}

/// The window has the password only while it shows it.
fn fill_password(w: &SettingsWindow) {
    let password = password().unwrap_or_else(|why| {
        log::warn!("{why}");
        None
    });
    w.set_remote_has_password(password.is_some());
    let shown = password.filter(|_| w.get_remote_password_shown());
    w.set_remote_password(shown.unwrap_or_default().into());
}

fn set_status(shell: &Shell, status: Status) {
    *shell.remote.status.borrow_mut() = status;
    settings_window::with_window(shell, |w| fill_status(shell, w));
}

pub(crate) fn fill_status(shell: &Shell, w: &SettingsWindow) {
    let status = shell.remote.status.borrow();
    w.set_remote_failed(matches!(*status, Status::Failed(_)));
    w.set_remote_running(matches!(*status, Status::On { .. }));
    let text = match &*status {
        Status::Off => tr!("Off").to_owned(),
        Status::Starting => tr!("Starting…").to_owned(),
        Status::Failed(why) => why.clone(),
        Status::On { clients } => {
            let settings = shell.settings.borrow().remote.clone();
            let address = address(settings.local_network);
            trn!(
                "On at {0}, port {1}: {n} program connected",
                "On at {0}, port {1}: {n} programs connected",
                *clients,
                address,
                settings.port
            )
        }
    };
    w.set_remote_status(text.into());
}

/// The address to type into the other program: this PC's in the local
/// network if the server listens there.
fn address(network: bool) -> String {
    let own = || {
        // Connecting a UDP socket sends nothing; it only picks the network
        // card. The address is one reserved for documentation.
        let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
        socket.connect("192.0.2.1:9").ok()?;
        Some(socket.local_addr().ok()?.ip().to_string())
    };
    (network.then(own).flatten()).unwrap_or_else(|| "127.0.0.1".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports() {
        assert_eq!(parse_port(" 4455 "), Ok(4455));
        assert_eq!(parse_port("65535"), Ok(65535));
        for bad in ["", "80", "1023", "65536", "-1", "abc", "44 55"] {
            assert!(parse_port(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_taken_port_names_obs() {
        let text = problem(&StartError::PortTaken, 4455);
        assert!(text.contains("4455") && text.contains("OBS"), "{text}");
    }

    #[test]
    fn hotkey_names_are_unique_and_plain() {
        let mut names: Vec<&str> = HotkeyAction::ALL.iter().map(|a| a.key()).collect();
        assert!((names.iter()).all(|n| {
            n.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        }));
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), HotkeyAction::ALL.len());
    }

    #[test]
    fn this_pc_only_needs_no_network() {
        assert_eq!(address(false), "127.0.0.1");
    }
}
