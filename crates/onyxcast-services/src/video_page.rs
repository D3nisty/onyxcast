//! The page that plays a video viewers asked for (`docs/concept.md` §5.52),
//! served to our own browser source from this PC. The sites' players want to
//! be on a page with an address, and the page tells when its video begins
//! and ends.
//!
//! The server listens only on this PC and only while a video plays, answers
//! only on an address nobody can guess, and has nothing but that page.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ring::rand::{SecureRandom, SystemRandom};

use crate::shared_video::{SharedVideo, VideoRefusal, VideoSite, mock};

/// The longest request that is read.
const MAX_REQUEST: usize = 16 * 1024;
/// How long one request may take. A browser also opens connections it may
/// want later and says nothing on them.
const PATIENCE: Duration = Duration::from_secs(5);
/// The most connections at once.
const MAX_CONNECTIONS: usize = 16;

/// What the page says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoNews {
    /// It plays, and is so many seconds long if the site says so. Comes
    /// again after every pause.
    Plays(Option<u32>),
    Ended,
    Failed(VideoRefusal),
}

pub type VideoSink = Arc<dyn Fn(VideoNews) + Send + Sync>;

/// The page of one video. Dropping it ends the server.
pub struct VideoPage {
    address: String,
    listeners: Vec<SocketAddr>,
    stop: Arc<AtomicBool>,
}

struct Site {
    /// `/` and the part of the address nobody can guess.
    path: String,
    port: u16,
    html: String,
    /// What the page may load.
    policy: String,
    news: VideoSink,
    connections: AtomicUsize,
}

impl VideoPage {
    /// Serves a page with `video` and a line below it, which may be empty.
    /// What happens to it goes to `news`, from other threads.
    pub fn open(video: &SharedVideo, line: &str, news: VideoSink) -> io::Result<Self> {
        let secret = |bytes: usize| -> io::Result<String> {
            let mut random = vec![0; bytes];
            (SystemRandom::new().fill(&mut random))
                .map_err(|_| io::Error::other("no random numbers"))?;
            Ok(random.iter().map(|b| format!("{b:02x}")).collect())
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let mut listeners = vec![listener];
        // Browsers try ::1 for "localhost" first, and wait for its refusal.
        listeners.extend(TcpListener::bind((Ipv6Addr::LOCALHOST, port)));

        let nonce = secret(12)?;
        let site = Arc::new(Site {
            path: format!("/{}", secret(16)?),
            port,
            html: html(video, line, &nonce),
            policy: policy(&nonce),
            news,
            connections: AtomicUsize::new(0),
        });
        let mut page = Self {
            // Twitch's player takes no address with numbers.
            address: format!("http://localhost:{port}{}", site.path),
            listeners: Vec::new(),
            stop: Arc::default(),
        };
        for listener in listeners {
            page.listeners.push(listener.local_addr()?);
            let (site, stop) = (site.clone(), page.stop.clone());
            std::thread::Builder::new()
                .name("video page".into())
                .spawn(move || serve(&listener, &site, &stop))?;
        }
        Ok(page)
    }

    /// What the browser source is to show.
    pub fn address(&self) -> &str {
        &self.address
    }
}

impl Drop for VideoPage {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wakes the threads up, so they see it.
        for address in &self.listeners {
            let _ = TcpStream::connect_timeout(address, Duration::from_millis(200));
        }
    }
}

fn serve(listener: &TcpListener, site: &Arc<Site>, stop: &Arc<AtomicBool>) {
    for connection in listener.incoming() {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let Ok(connection) = connection else {
            continue;
        };
        if site.connections.fetch_add(1, Ordering::Relaxed) >= MAX_CONNECTIONS {
            site.connections.fetch_sub(1, Ordering::Relaxed);
            continue;
        }
        let (at, stop) = (site.clone(), stop.clone());
        let spawned = std::thread::Builder::new()
            .name("video page request".into())
            .spawn(move || {
                let news = answer(connection, &at).unwrap_or_default();
                at.connections.fetch_sub(1, Ordering::Relaxed);
                if let Some(news) = news.filter(|_| !stop.load(Ordering::Relaxed)) {
                    (at.news)(news);
                }
            });
        if spawned.is_err() {
            site.connections.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Answers one request, and says what the page told with it.
fn answer(mut connection: TcpStream, site: &Site) -> io::Result<Option<VideoNews>> {
    connection.set_write_timeout(Some(PATIENCE))?;
    let Some(head) = read_head(&mut connection)? else {
        return Ok(None);
    };
    let (answer, news) = site.reply(&head);
    connection.write_all(answer.as_bytes())?;
    connection.flush()?;
    Ok(news)
}

/// The request up to its empty line; `None` if there is none.
fn read_head(connection: &mut TcpStream) -> io::Result<Option<String>> {
    let end = Instant::now() + PATIENCE;
    let mut head = Vec::new();
    let mut part = [0; 2048];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() || head.len() > MAX_REQUEST {
            return Ok(None);
        }
        connection.set_read_timeout(Some(left))?;
        let read = connection.read(&mut part)?;
        if read == 0 {
            return Ok(None);
        }
        head.extend_from_slice(&part[..read]);
        if head.windows(4).any(|w| w == b"\r\n\r\n") {
            return Ok(Some(String::from_utf8_lossy(&head).into_owned()));
        }
    }
}

impl Site {
    fn reply(&self, head: &str) -> (String, Option<VideoNews>) {
        let nothing = |status: &str| {
            let text =
                format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            (text, None)
        };
        let mut lines = head.split("\r\n");
        let mut first = lines.next().unwrap_or_default().split(' ');
        let (method, path) = (first.next(), first.next().unwrap_or_default());
        // A page elsewhere could have its own name lead to this PC.
        let host = (lines.filter_map(|line| line.split_once(':')))
            .find(|(name, _)| name.eq_ignore_ascii_case("host"))
            .map(|(_, host)| host.trim());
        if host != Some(&format!("localhost:{}", self.port)) {
            return nothing("403 Forbidden");
        }
        let Some(rest) = path.strip_prefix(self.path.as_str()) else {
            return nothing("404 Not Found");
        };
        match (method, rest) {
            (Some("GET"), "") => {
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\n\
                     Content-Length: {}\r\nCache-Control: no-store\r\n\
                     Content-Security-Policy: {}\r\n\
                     Referrer-Policy: origin\r\nX-Content-Type-Options: nosniff\r\n\
                     Connection: close\r\n\r\n{}",
                    self.html.len(),
                    self.policy,
                    self.html
                );
                (answer, None)
            }
            (Some("POST"), rest) => match news(rest) {
                Some(news) => (nothing("204 No Content").0, Some(news)),
                None => nothing("404 Not Found"),
            },
            _ => nothing("404 Not Found"),
        }
    }
}

/// What the page tells: `/plays/212`, `/ended` or `/failed/150`.
fn news(path: &str) -> Option<VideoNews> {
    let path = path.strip_prefix('/')?;
    let (what, number) = path.split_once('/').unwrap_or((path, "0"));
    let number: u32 = number.parse().ok()?;
    match what {
        "plays" => Some(VideoNews::Plays((number > 0).then_some(number))),
        "ended" => Some(VideoNews::Ended),
        "failed" => Some(VideoNews::Failed(VideoRefusal::from_code(number))),
        _ => None,
    }
}

fn policy(nonce: &str) -> String {
    let (scripts, frames) = match mock() {
        Some(mock) => (mock.clone(), mock),
        None => (
            "https://www.youtube.com".to_owned(),
            "https://www.youtube-nocookie.com https://www.youtube.com https://clips.twitch.tv"
                .to_owned(),
        ),
    };
    format!(
        "default-src 'none'; script-src 'nonce-{nonce}' {scripts}; frame-src {frames}; \
         connect-src 'self'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'"
    )
}

/// Our own marks for what is between tags.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// The line is below the player: nothing may cover any part of YouTube's.
fn html(video: &SharedVideo, line: &str, nonce: &str) -> String {
    let id = &video.id;
    let line = match line.trim() {
        "" => String::new(),
        line => format!("<div id=line>{}</div>", escape(line)),
    };
    let player = match video.site {
        VideoSite::YouTube => {
            let (scripts, frames) = match mock() {
                Some(mock) => (mock.clone(), mock),
                None => (
                    "https://www.youtube.com".to_owned(),
                    "https://www.youtube-nocookie.com".to_owned(),
                ),
            };
            let start = video.start;
            format!(
                "<div id=video><div id=player></div></div>{line}\
                 <script nonce={nonce}>
const say = (what) => fetch(location.pathname + '/' + what, {{ method: 'POST' }});
function onYouTubeIframeAPIReady() {{
  new YT.Player('player', {{
    width: '100%', height: '100%', host: '{frames}', videoId: '{id}',
    playerVars: {{ autoplay: 1, start: {start}, rel: 0, playsinline: 1, origin: location.origin }},
    events: {{
      onReady: (e) => e.target.playVideo(),
      onError: (e) => say('failed/' + Number(e.data)),
      onStateChange: (e) => {{
        if (e.data === 1) say('plays/' + Math.ceil(e.target.getDuration() || 0));
        if (e.data === 0) say('ended');
      }},
    }},
  }});
}}
</script><script nonce={nonce} src=\"{scripts}/iframe_api\"></script>"
            )
        }
        VideoSite::TwitchClip => {
            let site = mock().unwrap_or_else(|| "https://clips.twitch.tv".into());
            format!(
                "<div id=video><iframe id=clip allow=\"autoplay\" \
                 src=\"{site}/embed?clip={id}&amp;parent=localhost&amp;autoplay=true&amp;muted=false\">\
                 </iframe></div>{line}\
                 <script nonce={nonce}>
document.getElementById('clip').addEventListener('load',
  () => fetch(location.pathname + '/plays/0', {{ method: 'POST' }}));
</script>"
            )
        }
    };
    format!(
        "<!doctype html><html><head><meta charset=utf-8><title>Onyxcast</title><style>
html, body {{ margin: 0; height: 100%; background: #000; overflow: hidden; }}
body {{ display: flex; flex-direction: column; color: #fff; font: 600 36px 'Segoe UI', system-ui, sans-serif; }}
#video {{ flex: 1; min-height: 0; }}
iframe {{ display: block; width: 100%; height: 100%; border: 0; }}
#line {{ padding: 8px 18px 12px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }}
</style></head><body>{player}</body></html>"
    )
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, PoisonError, mpsc};

    use super::*;

    fn video(text: &str) -> SharedVideo {
        SharedVideo::find(text).unwrap()
    }

    fn ask(page: &VideoPage, request: &str) -> String {
        let mut connection = TcpStream::connect(page.listeners[0]).unwrap();
        connection.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        connection.read_to_string(&mut answer).unwrap();
        answer
    }

    #[test]
    fn serves_its_page_and_hears_of_the_video() {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let news: VideoSink = Arc::new(move |news| {
            let tx = tx.lock().unwrap_or_else(PoisonError::into_inner);
            let _ = tx.send(news);
        });
        let page = VideoPage::open(
            &video("youtu.be/dQw4w9WgXcQ?t=7"),
            "Ada: <b>\"Tom & Jerry\"",
            news,
        )
        .unwrap();
        let address = page.address().strip_prefix("http://").unwrap();
        let (host, path) = address.split_once('/').unwrap();
        assert!(host.starts_with("localhost:"));
        assert_eq!(path.len(), 32);
        let get = |path: &str, host: &str| {
            ask(
                &page,
                &format!("GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n"),
            )
        };

        let answer = get(path, host);
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
        assert!(answer.contains("videoId: 'dQw4w9WgXcQ'") && answer.contains("start: 7,"));
        assert!(answer.contains("Ada: &lt;b&gt;&quot;Tom &amp; Jerry&quot;"));
        let (_, body) = answer.split_once("\r\n\r\n").unwrap();
        assert!(answer.contains(&format!("Content-Length: {}\r\n", body.len())));

        // A guess, and a page elsewhere whose name leads to this PC.
        assert!(get("", host).starts_with("HTTP/1.1 404"));
        assert!(get("0123", host).starts_with("HTTP/1.1 404"));
        assert!(get(path, "example.com").starts_with("HTTP/1.1 403"));

        let tell = |what: &str| {
            let request = format!("POST /{path}/{what} HTTP/1.1\r\nHost: {host}\r\n\r\n");
            ask(&page, &request)
        };
        assert!(tell("plays/212").starts_with("HTTP/1.1 204"));
        assert!(tell("ended").starts_with("HTTP/1.1 204"));
        assert!(tell("failed/150").starts_with("HTTP/1.1 204"));
        assert!(tell("nonsense").starts_with("HTTP/1.1 404"));
        let mut heard: Vec<_> = (0..3)
            .map(|_| rx.recv_timeout(Duration::from_secs(5)).unwrap())
            .collect();
        heard.sort_by_key(|n| format!("{n:?}"));
        assert_eq!(
            heard,
            [
                VideoNews::Ended,
                VideoNews::Failed(VideoRefusal::OnlyThere),
                VideoNews::Plays(Some(212)),
            ]
        );

        // Gone with it: nobody listens any more.
        let listener = page.listeners[0];
        drop(page);
        let gone = (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            TcpStream::connect_timeout(&listener, Duration::from_millis(100)).is_err()
        });
        assert!(gone);
    }

    #[test]
    fn a_clip_is_in_twitchs_player() {
        let page = html(&video("clips.twitch.tv/Brave-Fox_1"), "", "abc");
        assert!(page.contains("/embed?clip=Brave-Fox_1&amp;parent=localhost"));
        assert!(!page.contains("id=line") && !page.contains("iframe_api"));
        assert_eq!(news("/plays/0"), Some(VideoNews::Plays(None)));
        assert_eq!(news("/plays/x"), None);
        assert_eq!(news("plays"), None);
    }
}
