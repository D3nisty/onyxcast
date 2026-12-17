//! Onyxcast app state and the command/event bus between the UI and the
//! engine (`docs/concept.md` §3).
//!
//! The core runs on its own thread, which owns the libobs [`Context`] and
//! every engine object. The UI talks to it only through [`Command`]s and
//! learns about changes only through [`Event`]s:
//!
//! ```text
//! UI thread ──Command──▶ bounded channel ──▶ core thread ──▶ libobs
//! UI thread ◀──Event── (event sink, e.g. slint::invoke_from_event_loop) ◀─┘
//! ```
//!
//! This crate never depends on the UI. libobs types stay inside
//! `onyxcast-obs`; the only engine type the UI sees is the native
//! [`PreviewWindow`] that hosts the preview.
//!
//! [`Context`]: onyxcast_obs::Context

#![cfg(windows)]

mod engine;
mod settings;
mod sources;

use std::path::PathBuf;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::thread::JoinHandle;
use std::time::Instant;

pub use onyxcast_obs::{
    NativeWindow, PreviewWindow, client_origin, cursor_position, is_minimized, is_on_a_monitor,
    set_dark_title_bar,
};
pub use settings::{SETTINGS_SCHEMA, Settings, app_dir};
pub use sources::SourceKind;

/// Identifies a scene for as long as the core runs.
pub type SceneId = u64;
/// Identifies a source in a scene for as long as the core runs.
pub type ItemId = u64;

/// Requests from the UI to the core. Handled one at a time, in order.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Starts rendering the preview into `window`, sized in physical pixels.
    /// The window must stay alive until [`Command::DetachPreview`] has been
    /// handled or the core has shut down.
    AttachPreview {
        window: NativeWindow,
        width: u32,
        height: u32,
    },
    /// The preview window's new size, in physical pixels.
    ResizePreview {
        width: u32,
        height: u32,
    },
    /// The preview's colour around the letterboxed canvas (RGB), from the theme.
    SetPreviewBackground([u8; 3]),
    /// Turns preview rendering on or off (off while minimised or hidden).
    SetPreviewEnabled(bool),
    /// Stops rendering into the preview window.
    DetachPreview,
    /// Adds an empty scene and makes it current.
    AddScene,
    RemoveScene(SceneId),
    SelectScene(SceneId),
    /// Adds a new source of this kind on top of the current scene.
    AddSource(SourceKind),
    RemoveSource(ItemId),
    SetSourceVisible(ItemId, bool),
    StartRecording,
    StopRecording,
}

/// A scene as the UI lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneInfo {
    pub id: SceneId,
    pub name: String,
}

/// A source of the current scene as the UI lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceInfo {
    pub id: ItemId,
    pub name: String,
    pub kind: SourceKind,
    pub visible: bool,
}

/// The recording output's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordingState {
    Idle,
    Recording {
        path: PathBuf,
        since: Instant,
    },
    /// Asked to stop; waiting for the file to be finished.
    Stopping,
}

/// Changes the core reports to the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// libobs is running and the default scene exists.
    Ready {
        /// The video encoder recordings will use, e.g. `"NVENC H.264"`.
        encoder: String,
    },
    /// libobs could not start. The core accepts no more commands.
    Failed(String),
    /// The scene list or the current scene changed.
    Scenes {
        scenes: Vec<SceneInfo>,
        current: Option<SceneId>,
    },
    /// The sources of the current scene changed, top-most first.
    Sources(Vec<SourceInfo>),
    Recording(RecordingState),
    /// Something to tell the user: a failure or a finished recording.
    Notice(String),
}

/// Settings for starting the core.
#[derive(Debug, Clone)]
pub struct CoreConfig {
    /// Where plugins keep their config and caches.
    pub plugin_config_dir: Option<PathBuf>,
    /// Folder for new recordings.
    pub recordings_dir: PathBuf,
}

impl Default for CoreConfig {
    fn default() -> Self {
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
        let videos = std::env::var_os("USERPROFILE")
            .map(|home| PathBuf::from(home).join("Videos"))
            .filter(|dir| dir.is_dir())
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            plugin_config_dir: appdata.map(|d| d.join("Onyxcast").join("plugin_config")),
            recordings_dir: std::path::absolute(&videos).unwrap_or(videos),
        }
    }
}

/// The running core thread. Dropping it shuts the core down and waits for
/// it, which stops a running recording first.
pub struct Core {
    commands: CommandSender,
    thread: Option<JoinHandle<()>>,
}

/// Sends commands to the core. Cheap to clone.
#[derive(Clone)]
pub struct CommandSender(SyncSender<Message>);

pub(crate) enum Message {
    Command(Command),
    Shutdown,
}

/// Commands that can wait in the queue. The UI never blocks on the core: when
/// the queue is full, further commands are dropped with a warning.
const QUEUE: usize = 256;

impl CommandSender {
    pub fn send(&self, command: Command) {
        match self.0.try_send(Message::Command(command)) {
            Ok(()) => {}
            Err(TrySendError::Full(Message::Command(command))) => {
                log::warn!("core is busy, dropping {command:?}");
            }
            Err(_) => log::debug!("core has shut down; command ignored"),
        }
    }
}

impl Core {
    /// Starts the core thread, which then starts libobs. `events` is called
    /// on the core thread for every [`Event`]; it must not block.
    pub fn spawn(
        config: CoreConfig,
        events: impl Fn(Event) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(QUEUE);
        let thread = std::thread::Builder::new()
            .name("onyxcast-core".into())
            .spawn(move || engine::run(&config, &rx, &events))?;
        Ok(Self {
            commands: CommandSender(tx),
            thread: Some(thread),
        })
    }

    pub fn sender(&self) -> CommandSender {
        self.commands.clone()
    }

    pub fn send(&self, command: Command) {
        self.commands.send(command);
    }

    /// Stops a running recording, shuts libobs down and waits for the core
    /// thread to finish. Blocks; a recording can take seconds to finish.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        // Shutdown must not be dropped like a command when the queue is full.
        let _ = self.commands.0.send(Message::Shutdown);
        if thread.join().is_err() {
            log::error!("the core thread panicked");
        }
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.stop();
    }
}
