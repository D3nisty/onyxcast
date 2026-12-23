//! A stand-in for Twitch on this PC, for testing the app without an account
//! (`docs/concept.md` §5.22). Only in debug builds.
//!
//! [`ENV`] names the mock server (`tools/twitch-mock.mjs`). Only a loopback
//! address is taken; anything else turns Twitch off rather than falling back
//! to the real one. While it is set, the login is a made-up one kept in
//! memory, and the app's secrets are never read or written.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use super::api::Endpoints;
use crate::{SecretKey, SecretStore};

/// The environment variable, e.g. `http://127.0.0.1:8099`.
const ENV: &str = "ONYXCAST_TWITCH_MOCK";

/// A stand-in for Twitch's list of ingest servers alone
/// (`tools/ingest-mock.mjs`).
const INGEST_ENV: &str = "ONYXCAST_INGEST_MOCK";

/// Where the ingest list comes from if not from Twitch: its own mock's or
/// else the Twitch mock's address, so that nothing real is contacted while
/// either is set.
pub(crate) fn ingests() -> Option<Result<String, String>> {
    let own = std::env::var_os(INGEST_ENV).map(|v| v.to_string_lossy().trim().to_owned());
    let base = own.filter(|v| !v.is_empty()).or_else(setting)?;
    Some(loopback(INGEST_ENV, &base))
}

/// The mock server's endpoints if one is asked for; an error if the address
/// is refused.
pub(crate) fn endpoints() -> Option<Result<Endpoints, String>> {
    Some(loopback(ENV, &setting()?).map(|base| Endpoints::at(&base)))
}

fn setting() -> Option<String> {
    let value = std::env::var_os(ENV)?.to_string_lossy().trim().to_owned();
    (!value.is_empty()).then_some(value)
}

/// `http://<loopback IP>:<port>`, nothing else. Names are refused too:
/// `localhost` can be made to point elsewhere.
pub(crate) fn loopback(variable: &str, text: &str) -> Result<String, String> {
    let socket = (text.trim_end_matches('/').strip_prefix("http://"))
        .and_then(|rest| rest.parse::<SocketAddr>().ok())
        .filter(|a| a.ip().is_loopback());
    match socket {
        Some(socket) => Ok(format!("http://{socket}")),
        None => Err(format!(
            "{variable} must be a loopback address like http://127.0.0.1:8099"
        )),
    }
}

/// The secrets to use instead of the app's while the mock is asked for.
pub fn secrets() -> Option<Arc<dyn SecretStore>> {
    setting()?;
    Some(Arc::new(Memory::new()))
}

/// Secrets in memory, with a made-up Twitch login.
struct Memory(Mutex<HashMap<SecretKey, String>>);

impl Memory {
    fn new() -> Self {
        let login = (SecretKey::TwitchRefreshToken, "mock-refresh".to_owned());
        Self(Mutex::new(HashMap::from([login])))
    }
}

impl SecretStore for Memory {
    fn load(&self, key: SecretKey) -> Option<String> {
        self.0.lock().ok()?.get(&key).cloned()
    }

    fn store(&self, key: SecretKey, value: &str) {
        if let Ok(mut secrets) = self.0.lock() {
            secrets.insert(key, value.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_addresses() {
        assert_eq!(
            loopback(ENV, "http://127.0.0.1:8099/").as_deref(),
            Ok("http://127.0.0.1:8099")
        );
        assert_eq!(
            loopback(ENV, "http://[::1]:80").as_deref(),
            Ok("http://[::1]:80")
        );
        for bad in [
            "https://api.twitch.tv",
            "http://192.168.1.5:8099",
            "http://0.0.0.0:8099",
            "http://localhost:8099",
            "http://127.0.0.1",
            "http://127.0.0.1:80@evil.example",
            "http://127.0.0.1:80/path",
            "127.0.0.1:80",
        ] {
            assert!(loopback(ENV, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_login_is_made_up() {
        let secrets = Memory::new();
        assert_eq!(
            secrets.load(SecretKey::TwitchRefreshToken).as_deref(),
            Some("mock-refresh")
        );
        assert_eq!(secrets.load(SecretKey::StreamlabsSocketToken), None);
        secrets.store(SecretKey::TwitchRefreshToken, "");
        assert_eq!(
            secrets.load(SecretKey::TwitchRefreshToken).as_deref(),
            Some("")
        );
    }
}
