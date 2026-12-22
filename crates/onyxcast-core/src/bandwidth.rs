//! What an upload test may be sent to, and with which key.
//!
//! A test must never put the user live. Only Twitch documents a way to send
//! a stream nobody sees: `?bandwidthtest=true` after the stream key. So a
//! [`BandwidthTest`] can only be made for Twitch's own servers, its key
//! always carries the flag, and the engine accepts nothing else
//! (`Context::create_upload_test` checks once more).

use std::fmt;

use onyxcast_i18n::tr;

use crate::{Redacted, ServiceServer};

/// The one service with a test mode, as `services.json` calls it.
pub const TWITCH: &str = "Twitch";

/// What the test sends, in kbit/s: enough for every setting Onyxcast
/// recommends. A faster line shows as "at least" this.
pub const BANDWIDTH_TEST_KBPS: u32 = 10_000;

/// How many servers a test tries before it gives up.
const MAX_SERVERS: usize = 3;

/// A stream key that Twitch hides the stream for.
#[derive(Clone, PartialEq, Eq)]
struct TestKey(String);

impl TestKey {
    /// Takes the key itself and drops whatever was pasted after it.
    fn new(key: &str) -> Option<Self> {
        let key = key.trim().split('?').next().unwrap_or_default();
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
        (!key.is_empty() && key.chars().all(plain))
            .then(|| Self(format!("{key}{}", onyxcast_obs::TEST_FLAG)))
    }
}

/// An upload test nobody can watch.
#[derive(Clone, PartialEq, Eq)]
pub struct BandwidthTest {
    key: TestKey,
    /// Best first; at least one.
    servers: Vec<ServiceServer>,
}

/// Neither the key nor an address belongs in a log.
impl fmt::Debug for BandwidthTest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let servers: Vec<&str> = self.servers.iter().map(|s| s.name.as_str()).collect();
        f.debug_struct("BandwidthTest")
            .field("key", &Redacted(&self.key.0))
            .field("servers", &servers)
            .finish()
    }
}

/// Why there can't be a test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BandwidthTestError {
    /// The service would show the test to viewers.
    NoTestMode,
    NoKey,
    BadKey,
    BadServer,
}

impl fmt::Display for BandwidthTestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoTestMode => {
                tr!("This service has no test mode, so viewers would see the test. Enter your upload rate by hand.")
            }
            Self::NoKey => tr!("The test needs your stream key."),
            Self::BadKey => tr!("This is not a Twitch stream key."),
            Self::BadServer => tr!("This is not one of Twitch's servers."),
        })
    }
}

impl BandwidthTest {
    /// A test of `servers`, best first, with the user's stream `key`.
    pub fn new(
        service: Option<&str>,
        key: &str,
        servers: &[ServiceServer],
    ) -> Result<Self, BandwidthTestError> {
        if service != Some(TWITCH) {
            return Err(BandwidthTestError::NoTestMode);
        }
        if key.trim().is_empty() {
            return Err(BandwidthTestError::NoKey);
        }
        let key = TestKey::new(key).ok_or(BandwidthTestError::BadKey)?;
        if servers.is_empty() || !servers.iter().all(|s| is_twitch_ingest(&s.url)) {
            return Err(BandwidthTestError::BadServer);
        }
        Ok(Self {
            key,
            servers: servers.iter().take(MAX_SERVERS).cloned().collect(),
        })
    }

    pub(crate) fn key(&self) -> &str {
        &self.key.0
    }

    pub(crate) fn servers(&self) -> &[ServiceServer] {
        &self.servers
    }
}

/// How an upload test is getting on.
#[derive(Debug, Clone, PartialEq)]
pub enum BandwidthTestState {
    Connecting {
        server: String,
    },
    Running {
        server: String,
        /// 0.0–1.0.
        progress: f32,
        /// The rate so far; 0 until it has settled.
        kbps: u32,
    },
    Done {
        server: String,
        /// At most [`BANDWIDTH_TEST_KBPS`], which means "at least".
        kbps: u32,
    },
    Failed(String),
    Cancelled,
}

/// Whether `url` is one of Twitch's ingest servers. Kick and others use the
/// same provider with addresses that look much the same, so only the exact
/// domains count. Debug builds also take this PC, for tests.
pub fn is_twitch_ingest(url: &str) -> bool {
    let url = url.trim();
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !(scheme.eq_ignore_ascii_case("rtmp") || scheme.eq_ignore_ascii_case("rtmps"))
        || rest.contains(|c: char| c.is_whitespace() || "?#@\\{}".contains(c))
    {
        return false;
    }
    let authority = rest.split('/').next().unwrap_or_default();
    let (host, port) = authority.split_once(':').unwrap_or((authority, "1935"));
    if port.parse::<u16>().is_err() {
        return false;
    }
    let host = host.to_ascii_lowercase();
    host == "ingest.global-contribute.live-video.net"
        || host.ends_with(".contribute.live-video.net")
        || host.ends_with(".twitch.tv")
        || (cfg!(debug_assertions) && host == "127.0.0.1")
}

/// Twitch's own choice of server, for when the chosen ones can't be
/// reached; as secure as `server`.
pub(crate) fn twitch_default(server: &str) -> &'static str {
    if server.trim().to_ascii_lowercase().starts_with("rtmps:") {
        "rtmps://ingest.global-contribute.live-video.net:443/app"
    } else {
        "rtmp://ingest.global-contribute.live-video.net/app"
    }
}

/// Where a stream to `server` goes on if that can't be reached: the other
/// servers it was measured against, then Twitch's own choice. Nothing for
/// other services, whose addresses are made for one streamer.
pub(crate) fn fallback_servers(server: &str, others: &[String]) -> Vec<String> {
    if !is_twitch_ingest(server) {
        return Vec::new();
    }
    let plain = |u: &str| u.trim().trim_end_matches('/').to_ascii_lowercase();
    let mut list: Vec<String> = Vec::new();
    // A test on this PC stays on this PC.
    let real = !server.contains("://127.0.0.1");
    let last = real.then(|| twitch_default(server).to_owned());
    for other in others.iter().cloned().chain(last) {
        let known =
            plain(&other) == plain(server) || list.iter().any(|s| plain(s) == plain(&other));
        if is_twitch_ingest(&other) && !known {
            list.push(other);
        }
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(url: &str) -> ServiceServer {
        ServiceServer {
            name: "Test".into(),
            url: url.into(),
        }
    }

    const EUROPE: &str = "rtmp://euc10.contribute.live-video.net/app/";

    #[test]
    fn a_test_always_carries_the_flag() {
        for key in [
            "live_123_AbC",
            " live_123_AbC\n",
            "live_123_AbC?bandwidthtest=true",
            "live_123_AbC?bandwidthtest=false",
            "live_123_AbC?foo=bar&bandwidthtest=0",
        ] {
            let test = BandwidthTest::new(Some(TWITCH), key, &[server(EUROPE)]).unwrap();
            assert_eq!(test.key(), "live_123_AbC?bandwidthtest=true", "{key:?}");
            assert!(onyxcast_obs::is_test_key(test.key()));
        }
    }

    #[test]
    fn no_test_without_a_test_mode() {
        let new = |service, key, url| BandwidthTest::new(service, key, &[server(url)]);
        let key = "live_1_a";
        for service in [None, Some("YouTube - RTMPS"), Some("Kick"), Some("twitch")] {
            assert_eq!(
                new(service, key, EUROPE),
                Err(BandwidthTestError::NoTestMode)
            );
        }
        assert_eq!(
            new(Some(TWITCH), " ", EUROPE),
            Err(BandwidthTestError::NoKey)
        );
        for bad in ["?bandwidthtest=true", "a b", "live#1", "live/1", "live&x=1"] {
            let got = new(Some(TWITCH), bad, EUROPE);
            assert_eq!(got, Err(BandwidthTestError::BadKey), "{bad}");
        }
        // The service's name alone isn't enough: Twitch's flag means
        // nothing to another platform's server.
        for url in [
            "rtmps://a.rtmps.youtube.com:443/live2",
            "rtmps://fa723fc1b171.global-contribute.live-video.net/app",
            "rtmp://ingest.example/app",
        ] {
            let got = new(Some(TWITCH), key, url);
            assert_eq!(got, Err(BandwidthTestError::BadServer), "{url}");
            let mixed = [server(EUROPE), server(url)];
            let got = BandwidthTest::new(Some(TWITCH), key, &mixed);
            assert_eq!(got, Err(BandwidthTestError::BadServer), "{url}");
        }
        let none = BandwidthTest::new(Some(TWITCH), key, &[]);
        assert_eq!(none, Err(BandwidthTestError::BadServer));
    }

    #[test]
    fn tells_twitchs_servers_from_lookalikes() {
        for url in [
            EUROPE,
            "rtmps://ingest.global-contribute.live-video.net:443/app",
            "RTMP://Live-FRA.twitch.tv/app",
        ] {
            assert!(is_twitch_ingest(url), "{url}");
        }
        for url in [
            "",
            "https://euc10.contribute.live-video.net/app",
            "rtmp://x.global-contribute.live-video.net/app",
            "rtmp://contribute.live-video.net.evil.example/app",
            "rtmp://evilcontribute.live-video.net/app",
            "rtmp://user@euc10.contribute.live-video.net/app",
            "rtmp://evil.example/euc10.contribute.live-video.net",
            "rtmp://euc10.contribute.live-video.net:x/app",
            "rtmp://euc10.contribute.live-video.net/app?x=1",
            "rtmp://localhost/app",
            "rtmp://192.168.1.2/app",
        ] {
            assert!(!is_twitch_ingest(url), "{url}");
        }
    }

    #[test]
    fn the_key_stays_out_of_logs() {
        let test = BandwidthTest::new(Some(TWITCH), "live_s3cr3t", &[server(EUROPE)]).unwrap();
        for text in [
            format!("{test:?}"),
            crate::Command::StartBandwidthTest(Box::new(test)).for_log(),
        ] {
            assert!(!text.contains("s3cr3t") && !text.contains("://"), "{text}");
        }
    }

    #[test]
    fn a_stream_falls_back_to_twitchs_other_servers() {
        let default = "rtmp://ingest.global-contribute.live-video.net/app";
        let other = "rtmp://cdg10.contribute.live-video.net/app";
        assert_eq!(
            fallback_servers(EUROPE, &[EUROPE.trim_end_matches('/').into(), other.into()]),
            [other, default]
        );
        // Neither an odd entry nor the same server twice.
        let odd = [
            "rtmp://elsewhere.example/app".into(),
            other.into(),
            other.into(),
        ];
        assert_eq!(fallback_servers(EUROPE, &odd), [other, default]);
        assert!(fallback_servers(default, &[]).is_empty());
        assert_eq!(
            fallback_servers("rtmps://euc10.contribute.live-video.net:443/app", &[]),
            ["rtmps://ingest.global-contribute.live-video.net:443/app"]
        );
        // Another service's key must not go anywhere else.
        assert!(fallback_servers("rtmps://a.rtmps.youtube.com/live2", &[other.into()]).is_empty());
        // A test on this PC never leaves it.
        assert!(fallback_servers("rtmp://127.0.0.1:9/app", &[]).is_empty());
    }
}
