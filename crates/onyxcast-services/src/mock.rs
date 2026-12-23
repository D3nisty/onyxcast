//! A stand-in for YouTube and Kick on this PC, for testing without accounts
//! (`docs/concept.md` §5.6). Only in debug builds.
//!
//! [`ENV`] names the mock server (`tools/chat-mock.mjs`), a loopback address
//! as for Twitch's; anything else turns both platforms off. While a mock is
//! set, every secret is made up or typed in the test and kept in memory.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::{SecretKey, SecretStore};

/// The environment variable, e.g. `http://127.0.0.1:8098`.
const ENV: &str = "ONYXCAST_CHAT_MOCK";
/// Set to `1`, the test starts with both accounts connected.
const LOGIN: &str = "ONYXCAST_CHAT_MOCK_LOGIN";

/// The mock server's address if one is asked for; an error if it is refused.
pub(crate) fn base() -> Option<Result<String, String>> {
    let value = std::env::var_os(ENV)?.to_string_lossy().trim().to_owned();
    (!value.is_empty()).then(|| crate::twitch::mock::loopback(ENV, &value))
}

/// Whether the test starts with both accounts connected.
pub(crate) fn logged_in() -> bool {
    base().is_some() && std::env::var_os(LOGIN).is_some_and(|v| v == "1")
}

/// The secrets to use instead of the app's while any mock is asked for.
pub fn secrets() -> Option<Arc<dyn SecretStore>> {
    let twitch = crate::twitch::mock::secrets();
    if base().is_none() {
        return twitch;
    }
    let mut secrets = HashMap::new();
    if twitch.is_some() {
        secrets.insert(SecretKey::TwitchRefreshToken, "mock-refresh".to_owned());
    }
    if logged_in() {
        for (key, value) in [
            (SecretKey::YouTubeClientSecret, "mock-secret"),
            (SecretKey::YouTubeRefreshToken, "mock-google-refresh"),
            (SecretKey::KickClientSecret, "mock-secret"),
            (SecretKey::KickRefreshToken, "mock-kick-refresh"),
        ] {
            secrets.insert(key, value.to_owned());
        }
    }
    Some(Arc::new(Memory(Mutex::new(secrets))))
}

struct Memory(Mutex<HashMap<SecretKey, String>>);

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

/// Opens a login page of the mock without a browser, so a test takes the
/// focus from nobody: it asks for the page and follows its one redirect to
/// Onyxcast. False if `uri` isn't the mock's.
pub fn visit(uri: &str) -> bool {
    let Some(Ok(base)) = base() else {
        return false;
    };
    if !uri.starts_with(&format!("{base}/")) {
        return false;
    }
    let uri = uri.to_owned();
    std::thread::spawn(move || {
        let agent = crate::net::local_agent();
        let Ok(page) = agent.get(&uri).call() else {
            return;
        };
        let back = (page.headers().get("location"))
            .and_then(|l| l.to_str().ok())
            .and_then(|l| l.strip_prefix("http://localhost:"));
        if let Some(back) = back {
            let _ = agent.get(format!("http://127.0.0.1:{back}")).call();
        }
    });
    true
}
