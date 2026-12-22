//! Twitch's ingest servers and which one is nearest (`docs/concept.md`
//! §5.28).
//!
//! The list is public (`GET https://ingest.twitch.tv/ingests`, no login).
//! Nearest means: takes the least time to open a connection. Nothing is
//! sent over those connections.

use std::collections::VecDeque;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use serde::Deserialize;

use crate::net::{agent, no_answer};

const LIST: &str = "https://ingest.twitch.tv";

/// Longer than this and the server is no good for streaming anyway.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(1500);
/// Each server's best of this many.
const ATTEMPTS: usize = 2;
/// How many servers are tried at the same time.
const AT_ONCE: usize = 16;
/// For all of them. Whoever hasn't answered by then counts as unreachable;
/// looking up a name can hang for longer when the network is down.
const DEADLINE: Duration = Duration::from_secs(8);

/// An ingest server and how far away it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ingest {
    pub name: String,
    /// The server URL, without a stream key.
    pub url: String,
    /// How long connecting took; `None` if it couldn't be reached.
    pub connect_ms: Option<u32>,
}

#[derive(Deserialize)]
struct List {
    ingests: Vec<Listed>,
}

#[derive(Deserialize)]
struct Listed {
    name: String,
    url_template: String,
}

/// Fetches Twitch's list, or takes `built_in` if that fails, measures every
/// server that `accept`s and sorts them, nearest first. Blocks for some
/// seconds at worst.
pub fn nearest_ingests(
    built_in: Vec<(String, String)>,
    accept: impl Fn(&str) -> bool,
) -> Result<Vec<Ingest>, String> {
    let servers = match base() {
        // Never the real servers in a test.
        Some(mock) => fetch(&mock?)?,
        None => fetch(LIST).unwrap_or_else(|err| {
            log::info!("Twitch's server list is not available: {err}");
            built_in
        }),
    };
    let servers: Vec<_> = servers.into_iter().filter(|(_, url)| accept(url)).collect();
    if servers.is_empty() {
        return Err(tr!("Twitch's list of servers is empty").into());
    }
    let measured = measure(servers);
    if measured.iter().all(|s| s.connect_ms.is_none()) {
        return Err(tr!("None of the servers could be reached. Check your connection.").into());
    }
    Ok(measured)
}

/// The stand-in for Twitch's list in tests of the app (debug builds only).
fn base() -> Option<Result<String, String>> {
    #[cfg(debug_assertions)]
    return super::mock::ingests();
    #[cfg(not(debug_assertions))]
    None
}

fn fetch(base: &str) -> Result<Vec<(String, String)>, String> {
    #[cfg(debug_assertions)]
    let agent = if base == LIST {
        agent()
    } else {
        crate::net::local_agent()
    };
    #[cfg(not(debug_assertions))]
    let agent = agent();
    let mut response = (agent.get(format!("{base}/ingests")).call()).map_err(|e| no_answer(&e))?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    let list: List = response.body_mut().read_json().map_err(|e| no_answer(&e))?;
    Ok(servers(list))
}

fn servers(list: List) -> Vec<(String, String)> {
    (list.ingests.into_iter())
        .filter_map(|ingest| {
            let url = ingest.url_template.strip_suffix("/{stream_key}")?;
            Some((ingest.name.trim().to_owned(), url.to_owned()))
        })
        .collect()
}

/// The host and port of an RTMP URL.
fn endpoint(url: &str) -> Option<(String, u16)> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let default = match scheme.to_ascii_lowercase().as_str() {
        "rtmp" => 1935,
        "rtmps" => 443,
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, port.parse().ok()?),
        None => (authority, default),
    };
    (!host.is_empty()).then(|| (host.to_owned(), port))
}

/// Measures all of them side by side and sorts them, nearest first and the
/// unreachable ones last.
fn measure(servers: Vec<(String, String)>) -> Vec<Ingest> {
    let mut list: Vec<Ingest> = (servers.into_iter())
        .map(|(name, url)| Ingest {
            name,
            url,
            connect_ms: None,
        })
        .collect();
    let queue: VecDeque<_> = (list.iter().map(|s| endpoint(&s.url)).enumerate())
        .filter_map(|(i, endpoint)| Some((i, endpoint?)))
        .collect();
    let threads = queue.len().min(AT_ONCE);
    let queue = Arc::new(Mutex::new(queue));
    let (tx, rx) = mpsc::channel();
    for _ in 0..threads {
        let (queue, tx) = (queue.clone(), tx.clone());
        let worker = move || {
            loop {
                let next = queue.lock().ok().and_then(|mut q| q.pop_front());
                let Some((i, endpoint)) = next else { return };
                if tx.send((i, connect_time(&endpoint))).is_err() {
                    return;
                }
            }
        };
        let name = "ingest-ping".into();
        if let Err(err) = std::thread::Builder::new().name(name).spawn(worker) {
            log::warn!("cannot measure an ingest server: {err}");
        }
    }
    drop(tx);
    let end = Instant::now() + DEADLINE;
    while let Ok((i, time)) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
        // Rounded up: nothing is 0 ms away.
        list[i].connect_ms = time.map(|t| (t.as_micros() as u32).div_ceil(1000).max(1));
    }
    // Stable: equally near ones keep Twitch's order.
    list.sort_by_key(|s| s.connect_ms.unwrap_or(u32::MAX));
    list
}

fn connect_time((host, port): &(String, u16)) -> Option<Duration> {
    // Looked up first, so that DNS doesn't count.
    let addresses: Vec<SocketAddr> = (host.as_str(), *port).to_socket_addrs().ok()?.collect();
    // IPv4 if there is one: IPv6 is more often set up but broken.
    let address = (addresses.iter().find(|a| a.is_ipv4())).or(addresses.first())?;
    let mut best: Option<Duration> = None;
    for _ in 0..ATTEMPTS {
        let started = Instant::now();
        match TcpStream::connect_timeout(address, CONNECT_TIMEOUT) {
            Ok(_) => best = Some(started.elapsed().min(best.unwrap_or(Duration::MAX))),
            Err(_) => break,
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;

    /// As documented, plus fields Twitch may add.
    const LIST: &str = r#"{"ingests":[
        {"_id":0,"availability":1.0,"default":false,"name":"Default",
         "url_template":"rtmp://ingest.global-contribute.live-video.net/app/{stream_key}",
         "url_template_secure":"rtmps://ingest.global-contribute.live-video.net/app/{stream_key}",
         "priority":0},
        {"_id":24,"availability":1.0,"default":true,"name":"Europe: Germany, Frankfurt (2) ",
         "url_template":"rtmp://fra05.contribute.live-video.net/app/{stream_key}","priority":1},
        {"_id":25,"name":"Odd","url_template":"rtmp://odd.example/app"}
    ],"new":1}"#;

    #[test]
    fn reads_the_documented_list() {
        assert_eq!(
            servers(serde_json::from_str(LIST).unwrap()),
            [
                (
                    "Default".to_owned(),
                    "rtmp://ingest.global-contribute.live-video.net/app".to_owned()
                ),
                (
                    "Europe: Germany, Frankfurt (2)".to_owned(),
                    "rtmp://fra05.contribute.live-video.net/app".to_owned()
                ),
            ]
        );
        assert!(serde_json::from_str::<List>("{}").is_err());
    }

    #[test]
    fn finds_the_port() {
        let at = |url| endpoint(url).map(|(host, port)| format!("{host} {port}"));
        assert_eq!(
            at("rtmp://a.example/app").as_deref(),
            Some("a.example 1935")
        );
        assert_eq!(
            at("rtmps://a.example/app").as_deref(),
            Some("a.example 443")
        );
        assert_eq!(at("rtmp://a.example:80").as_deref(), Some("a.example 80"));
        for bad in [
            "",
            "a.example",
            "https://a.example/app",
            "rtmp:///app",
            "rtmp://a:b/app",
        ] {
            assert_eq!(at(bad), None, "{bad}");
        }
    }

    #[test]
    fn fetches_measures_and_sorts() {
        // Two that answer (the system accepts for them) and one that is gone.
        let near = [(); 2].map(|()| TcpListener::bind("127.0.0.1:0").unwrap());
        let gone = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = |l: &TcpListener| format!("rtmp://{}/app", l.local_addr().unwrap());
        let (a, b, dead) = (url(&near[0]), url(&near[1]), url(&gone));
        drop(gone);

        let web = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", web.local_addr().unwrap());
        let entry = |name: &str, url: &str| {
            format!(r#"{{"name":"{name}","url_template":"{url}/{{stream_key}}"}}"#)
        };
        let entries = [entry("Gone", &dead), entry("A", &a), entry("B", &b)];
        let body = format!(r#"{{"ingests":[{}]}}"#, entries.join(","));
        let server = std::thread::spawn(move || {
            let (mut socket, _) = web.accept().unwrap();
            let mut request = [0; 2048];
            let read = socket.read(&mut request).unwrap();
            let length = body.len();
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            )
            .unwrap();
            String::from_utf8_lossy(&request[..read]).into_owned()
        });
        let list = fetch(&base).unwrap();
        assert!(server.join().unwrap().starts_with("GET /ingests "));
        assert_eq!(list.len(), 3);

        let measured = measure(list);
        assert_eq!(measured.len(), 3);
        assert!(measured[0].connect_ms.is_some() && measured[1].connect_ms.is_some());
        assert!(measured[0].connect_ms <= measured[1].connect_ms);
        assert_eq!(
            (measured[2].name.as_str(), measured[2].connect_ms),
            ("Gone", None)
        );
        assert!(measure(Vec::new()).is_empty());
    }
}
