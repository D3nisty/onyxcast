//! HTTP and WebSocket plumbing shared by the services.

use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

/// How long one blocking WebSocket read waits before the thread checks
/// whether it should stop.
const READ_SLICE: Duration = Duration::from_millis(500);

/// How long an unused HTTP connection is kept for the next request. Servers
/// close theirs without a word, often after 5 s; a request sent then fails,
/// and one that changes something must not simply be sent again.
const MAX_IDLE: Duration = Duration::from_secs(3);

/// The HTTP client: system certificates, a 15 s limit per request, and
/// error statuses returned as responses (their bodies explain them).
pub(crate) fn agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(Duration::from_secs(15)))
        .max_idle_age(MAX_IDLE)
        .http_status_as_error(false)
        .user_agent(concat!("Onyxcast/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// The HTTP client for a server on this PC (tests and the Twitch mock): no
/// proxy, and it never follows a redirect elsewhere.
#[cfg(debug_assertions)]
pub(crate) fn local_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .timeout_global(Some(Duration::from_secs(15)))
        .max_idle_age(MAX_IDLE)
        .http_status_as_error(false)
        .build()
        .into()
}

/// The HTTP client for the League of Legends game on this PC, and nothing
/// else ([`crate::lol`]): the game signs its certificate itself, so any is
/// accepted. No proxy, and no redirect is followed.
pub(crate) fn game_agent(timeout: Duration) -> ureq::Agent {
    use ureq::tls::{TlsConfig, TlsProvider};
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .disable_verification(true)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .proxy(None)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .timeout_global(Some(timeout))
        .max_idle_age(MAX_IDLE)
        .http_status_as_error(false)
        .build()
        .into()
}

/// Why a request got no answer, for the user. Never includes the URL.
pub(crate) fn no_answer(error: &ureq::Error) -> String {
    use std::io::ErrorKind as K;
    let text = match error {
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => {
            tr!("No connection to the server; check your internet connection")
        }
        ureq::Error::Timeout(_) => tr!("The server did not answer in time; try again"),
        ureq::Error::Io(e) => {
            // Windows' own words, for the log only.
            log::info!("HTTP: {e}");
            match e.kind() {
                K::ConnectionRefused
                | K::HostUnreachable
                | K::NetworkUnreachable
                | K::NetworkDown
                | K::NotConnected => {
                    tr!("No connection to the server; check your internet connection")
                }
                K::TimedOut | K::WouldBlock => {
                    tr!("The server did not answer in time; try again")
                }
                K::ConnectionReset | K::ConnectionAborted | K::BrokenPipe | K::UnexpectedEof => {
                    tr!("The connection was lost before an answer came; try again")
                }
                _ => tr!("The connection to the server failed; try again"),
            }
        }
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => {
            tr!("No secure connection to the server")
        }
        _ => tr!("The connection to the server failed; try again"),
    };
    text.into()
}

/// A flag a thread checks to know it should end; set when its handle drops.
#[derive(Clone, Default)]
pub(crate) struct StopFlag(Arc<AtomicBool>);

impl StopFlag {
    pub(crate) fn stop(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// Sleeps up to `duration`, returning early (true) once stopped.
    pub(crate) fn sleep(&self, duration: Duration) -> bool {
        let end = Instant::now() + duration;
        while Instant::now() < end {
            if self.is_stopped() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100).min(end - Instant::now()));
        }
        self.is_stopped()
    }
}

/// Doubling delays for reconnects: 1 s up to a minute.
pub(crate) struct Backoff(Duration);

impl Backoff {
    pub(crate) fn new() -> Self {
        Self(Duration::from_secs(1))
    }

    pub(crate) fn reset(&mut self) {
        self.0 = Duration::from_secs(1);
    }

    pub(crate) fn next(&mut self) -> Duration {
        let delay = self.0;
        self.0 = (self.0 * 2).min(Duration::from_secs(60));
        delay
    }
}

pub(crate) type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

/// Opens a WebSocket whose reads time out regularly (see [`read`]).
pub(crate) fn connect(url: &str) -> Result<Socket, String> {
    let (socket, _) = tungstenite::connect(url).map_err(|e| describe(&e))?;
    let tcp = match socket.get_ref() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::Rustls(s) => s.get_ref(),
        _ => return Err(tr!("unsupported stream").into()),
    };
    tcp.set_read_timeout(Some(READ_SLICE))
        .map_err(|e| e.to_string())?;
    Ok(socket)
}

/// What one read gave.
pub(crate) enum Read {
    Text(String),
    /// Nothing arrived within the read slice.
    Idle,
    Closed(String),
}

/// Reads the next text frame. Pings are answered by tungstenite.
pub(crate) fn read(socket: &mut Socket) -> Read {
    match socket.read() {
        Ok(Message::Text(text)) => Read::Text(text.to_string()),
        Ok(Message::Close(frame)) => Read::Closed(
            frame.map_or_else(|| tr!("closed").into(), |f| tr!("closed: {0}", f.reason)),
        ),
        Ok(_) => Read::Idle,
        Err(tungstenite::Error::Io(e))
            if matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) =>
        {
            // Send a pending pong, if any.
            let _ = socket.flush();
            Read::Idle
        }
        Err(e) => Read::Closed(describe(&e)),
    }
}

/// A WebSocket error for the user. Never includes the URL, which may carry
/// a token.
fn describe(error: &tungstenite::Error) -> String {
    match error {
        tungstenite::Error::Http(response) => format!("HTTP {}", response.status()),
        tungstenite::Error::Io(e) => {
            log::info!("WebSocket: {e}");
            match e.kind() {
                std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::UnexpectedEof => tr!("connection lost").into(),
                _ => tr!("unable to connect").into(),
            }
        }
        tungstenite::Error::Tls(e) => format!("TLS: {e}"),
        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => {
            tr!("connection closed").into()
        }
        // "Unable to connect to <the whole URL>": with Streamlabs' token.
        tungstenite::Error::Url(tungstenite::error::UrlError::UnableToConnect(_)) => {
            tr!("unable to connect").into()
        }
        other => other.to_string(),
    }
}

/// Percent-encodes a query value.
pub(crate) fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_backs_off() {
        assert_eq!(encode("a b&c/ü"), "a%20b%26c%2F%C3%BC");
        let mut b = Backoff::new();
        let delays: Vec<u64> = (0..8).map(|_| b.next().as_secs()).collect();
        assert_eq!(delays, [1, 2, 4, 8, 16, 32, 60, 60]);
        b.reset();
        assert_eq!(b.next().as_secs(), 1);
    }

    /// A connection the server may have closed by now isn't used again.
    #[test]
    fn idle_connections_are_dropped_early() {
        assert_eq!(agent().config().max_idle_age(), MAX_IDLE);
        assert_eq!(local_agent().config().max_idle_age(), MAX_IDLE);
        assert!(MAX_IDLE < Duration::from_secs(5));
    }

    #[test]
    fn connection_errors_are_readable() {
        use std::io::{Error, ErrorKind, Read as _};
        // The server takes the request and closes without an answer.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 1024]);
        });
        let url = format!("http://{address}/secret");
        let error = local_agent().get(&url).call().unwrap_err();
        server.join().unwrap();
        assert!(no_answer(&error).contains("lost"), "{error:?}");
        // Now nobody listens there.
        let error = local_agent().get(&url).call().unwrap_err();
        assert!(no_answer(&error).contains("No connection"), "{error:?}");

        let bad = ureq::Error::BadUri("https://x.example/?token=SECRET".into());
        assert!(!no_answer(&bad).contains("SECRET"));
        // Windows' text and number stay out.
        for code in [10053, 10054, 10060, 10061, 10065, 5] {
            let io = Error::from_raw_os_error(code);
            let raw = io.to_string();
            let text = no_answer(&ureq::Error::Io(io));
            assert!(!text.contains("os error") && !raw.contains(&text), "{text}");
            let socket = tungstenite::Error::Io(Error::from_raw_os_error(code));
            assert!(!describe(&socket).contains("os error"));
        }
        let lost = tungstenite::Error::Io(Error::from(ErrorKind::ConnectionReset));
        assert_eq!(describe(&lost), "connection lost");
    }

    #[test]
    fn errors_leave_the_url_out() {
        use tungstenite::error::UrlError;
        let url = "wss://sockets.streamlabs.com/socket.io/?token=SECRET&EIO=3";
        let error = tungstenite::Error::Url(UrlError::UnableToConnect(url.into()));
        // tungstenite itself would print it.
        assert!(error.to_string().contains("SECRET"));
        let text = describe(&error);
        assert!(!text.contains("SECRET") && !text.contains("://"), "{text}");
        assert_eq!(text, "unable to connect");
    }
}
