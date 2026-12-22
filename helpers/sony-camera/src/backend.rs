//! What the helper needs from a camera library. Sony's SDK ([`crate::sdk`])
//! and the simulated camera ([`crate::sim`]) both provide it.

use std::sync::mpsc::Sender;

use crate::Message;

/// A camera a search found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// Tells it apart from others and stays the same between searches.
    pub key: String,
    pub name: String,
    pub model: String,
    /// Its IP address; empty for USB.
    pub address: String,
    pub usb: bool,
    /// It wants a user name and password.
    pub login: bool,
    /// It wants to be paired first.
    pub pairing: bool,
}

/// Which camera to connect: one from a search by its key, or one on the
/// network by its address and model.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Target {
    pub key: String,
    pub address: String,
    pub model: String,
    pub login: bool,
    pub user: String,
    pub password: String,
    pub fingerprint: String,
}

/// Why something failed: a word of the protocol, and the library's own error
/// number for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub reason: String,
    pub code: u32,
}

impl Fault {
    pub fn new(reason: &str) -> Self {
        Self {
            reason: reason.into(),
            code: 0,
        }
    }
}

/// A property as the camera reports it: numbers, not yet names.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Raw {
    pub name: String,
    pub value: i64,
    pub writable: bool,
    /// `values` holds the smallest and largest value and the step.
    pub range: bool,
    pub values: Vec<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Holds or lets go of autofocus.
    Autofocus(bool),
    /// Moves the focus nearer (negative) or farther.
    Focus(i32),
    /// Zooms out (negative) or in until 0.
    Zoom(i32),
    /// Starts or stops the recording on the camera's card.
    Record(bool),
}

/// News about a connection. `session` is the number the connection was made
/// with, so that late news about an old one can be told apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct News {
    pub session: u64,
    pub event: Event,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Connected,
    /// The library tries to get the connection back by itself.
    Reconnecting,
    Reconnected,
    Disconnected(Fault),
    /// Connecting failed, or something went wrong later.
    Failed(Fault),
    /// Some properties have new values.
    Changed,
}

pub trait Backend {
    /// The library's version; `None` for a helper built without one.
    fn library(&self) -> Option<String>;
    fn simulated(&self) -> bool {
        false
    }
    /// The models a camera can have that is added by its address.
    fn models(&self) -> Vec<String>;
    /// Names for a property's numbers.
    fn tokens(&self) -> Vec<(String, String, i64)>;
    /// Blocks for a few seconds.
    fn search(&mut self) -> Result<Vec<Found>, Fault>;
    fn fingerprint(&mut self, target: &Target) -> Result<String, Fault>;
    /// Starts connecting; how it went comes as [`News`].
    fn connect(&mut self, session: u64, target: &Target) -> Result<(), Fault>;
    fn disconnect(&mut self, session: u64);
    fn read(&mut self, session: u64) -> Result<Vec<Raw>, Fault>;
    /// Only asks for the value; a camera may ignore it without a word.
    fn write(&mut self, session: u64, property: &str, value: i64) -> Result<(), Fault>;
    fn act(&mut self, session: u64, action: Action) -> Result<(), Fault>;
}

/// The helper as it is built without the SDK: it can only say so.
pub struct Nothing;

impl Backend for Nothing {
    fn library(&self) -> Option<String> {
        None
    }
    fn models(&self) -> Vec<String> {
        Vec::new()
    }
    fn tokens(&self) -> Vec<(String, String, i64)> {
        Vec::new()
    }
    fn search(&mut self) -> Result<Vec<Found>, Fault> {
        Err(Fault::new("no_library"))
    }
    fn fingerprint(&mut self, _: &Target) -> Result<String, Fault> {
        Err(Fault::new("no_library"))
    }
    fn connect(&mut self, _: u64, _: &Target) -> Result<(), Fault> {
        Err(Fault::new("no_library"))
    }
    fn disconnect(&mut self, _: u64) {}
    fn read(&mut self, _: u64) -> Result<Vec<Raw>, Fault> {
        Err(Fault::new("no_library"))
    }
    fn write(&mut self, _: u64, _: &str, _: i64) -> Result<(), Fault> {
        Err(Fault::new("no_library"))
    }
    fn act(&mut self, _: u64, _: Action) -> Result<(), Fault> {
        Err(Fault::new("no_library"))
    }
}

/// Passes news on to the helper's main thread.
#[derive(Clone)]
pub struct Outlet(pub Sender<Message>);

impl Outlet {
    pub fn tell(&self, session: u64, event: Event) {
        let _ = self.0.send(Message::News(News { session, event }));
    }
}
