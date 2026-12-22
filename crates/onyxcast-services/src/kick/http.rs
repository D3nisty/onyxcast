//! A tiny HTTP server on this PC: the browser comes back to it from Kick's
//! login page, and a tunnel the user set up brings Kick's events to it.
//!
//! Through the tunnel anyone can reach it, so it takes little: short
//! requests, few at once, and each connection for a moment only. Who sent
//! an event is the caller's to check.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::net::StopFlag;

/// Connections answered at the same time; more are dropped.
const AT_ONCE: usize = 16;
/// The longest head and body taken. Kick's events are far smaller.
const HEAD: u64 = 16 << 10;
const BODY: usize = 256 << 10;
/// How long a client may keep the server waiting for each piece.
const PATIENCE: Duration = Duration::from_secs(5);

pub(super) struct Request {
    pub method: String,
    pub path: String,
    /// `key=value` pairs, decoded.
    pub query: Vec<(String, String)>,
    /// Names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub(super) fn header(&self, name: &str) -> Option<&str> {
        (self.headers.iter()).find_map(|(key, value)| (key == name).then_some(value.as_str()))
    }

    pub(super) fn query(&self, name: &str) -> Option<&str> {
        (self.query.iter()).find_map(|(key, value)| (key == name).then_some(value.as_str()))
    }
}

pub(super) struct Reply {
    pub status: u16,
    /// Plain text for whoever asked.
    pub text: String,
}

type Handler = Arc<dyn Fn(&Request) -> Reply + Send + Sync>;

/// The running server; dropping it frees the port.
pub(super) struct Server {
    address: SocketAddr,
    stop: StopFlag,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    /// Listens on 127.0.0.1 only. Port 0 takes any free one.
    pub(super) fn start(port: u16, handler: Handler) -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        let address = listener.local_addr()?;
        let stop = StopFlag::default();
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("Kick events".into())
            .spawn(move || {
                let busy = Arc::new(AtomicUsize::new(0));
                for stream in listener.incoming() {
                    if flag.is_stopped() {
                        return;
                    }
                    let Ok(stream) = stream else {
                        // E.g. out of handles: don't spin.
                        std::thread::sleep(Duration::from_millis(100));
                        continue;
                    };
                    if busy.fetch_add(1, Ordering::SeqCst) >= AT_ONCE {
                        busy.fetch_sub(1, Ordering::SeqCst);
                        continue;
                    }
                    let (handler, done) = (handler.clone(), busy.clone());
                    let spawned =
                        std::thread::Builder::new()
                            .name("Kick event".into())
                            .spawn(move || {
                                let _ = serve(stream, &handler);
                                done.fetch_sub(1, Ordering::SeqCst);
                            });
                    if spawned.is_err() {
                        busy.fetch_sub(1, Ordering::SeqCst);
                    }
                }
            })?;
        Ok(Self {
            address,
            stop,
            thread: Some(thread),
        })
    }

    #[cfg(test)]
    pub(super) fn address(&self) -> SocketAddr {
        self.address
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.stop();
        // Wakes the thread, which waits for the next connection.
        if TcpStream::connect_timeout(&self.address, Duration::from_secs(1)).is_ok()
            && let Some(thread) = self.thread.take()
        {
            let _ = thread.join();
        }
    }
}

fn serve(mut stream: TcpStream, handler: &Handler) -> std::io::Result<()> {
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    let reply = match read_request(&stream) {
        Ok(request) => handler(&request),
        Err(status) => Reply {
            status,
            text: String::new(),
        },
    };
    write!(
        stream,
        "HTTP/1.1 {} Onyxcast\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
        reply.status,
        reply.text.len(),
        reply.text
    )?;
    stream.flush()
}

/// Reads a request, or says with which status to refuse it.
fn read_request(stream: &TcpStream) -> Result<Request, u16> {
    let mut reader = BufReader::new(stream);
    let mut head = Vec::new();
    {
        let mut limited = (&mut reader).take(HEAD);
        loop {
            let start = head.len();
            let read = limited.read_until(b'\n', &mut head).map_err(|_| 408_u16)?;
            if read == 0 {
                return Err(if limited.limit() == 0 { 431 } else { 400 });
            }
            if matches!(&head[start..], b"\r\n" | b"\n") {
                break;
            }
        }
    }
    let head = String::from_utf8(head).map_err(|_| 400_u16)?;
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, target) = (
        first.next().unwrap_or_default(),
        first.next().ok_or(400_u16)?,
    );
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut request = Request {
        method: method.to_owned(),
        path: path.to_owned(),
        query: (query.split('&'))
            .filter_map(|pair| pair.split_once('='))
            .map(|(key, value)| (decode(key), decode(value)))
            .collect(),
        headers,
        body: Vec::new(),
    };
    if request.header("transfer-encoding").is_some() {
        read_chunks(&mut reader, &mut request.body)?;
    } else if let Some(length) = request.header("content-length") {
        let length = length.parse::<usize>().map_err(|_| 400_u16)?;
        if length > BODY {
            return Err(413);
        }
        request.body.resize(length, 0);
        (reader.read_exact(&mut request.body)).map_err(|_| 408_u16)?;
    }
    Ok(request)
}

/// A body in chunks, which some tunnels make of the original.
fn read_chunks(reader: &mut BufReader<&TcpStream>, body: &mut Vec<u8>) -> Result<(), u16> {
    let line = |reader: &mut BufReader<&TcpStream>| -> Result<String, u16> {
        let mut line = String::new();
        (reader.take(1024).read_line(&mut line)).map_err(|_| 408_u16)?;
        Ok(line.trim_end().to_owned())
    };
    loop {
        let size = line(reader)?;
        let size = size.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size, 16).map_err(|_| 400_u16)?;
        if size > BODY - body.len() {
            return Err(413);
        }
        if size == 0 {
            return Ok(());
        }
        let start = body.len();
        body.resize(start + size, 0);
        (reader.read_exact(&mut body[start..])).map_err(|_| 408_u16)?;
        if !line(reader)?.is_empty() {
            return Err(400);
        }
    }
}

/// Undoes percent-encoding (and `+` for a space).
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                if let (Some(high), Some(low)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    out.push((high * 16 + low) as u8);
                    i += 2;
                } else {
                    out.push(b'%');
                }
            }
            b'+' => out.push(b' '),
            other => out.push(other),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(address: SocketAddr, request: &str) -> String {
        let mut stream = TcpStream::connect(address).unwrap();
        // It may be refused before all of it is sent.
        let _ = stream.write_all(request.as_bytes());
        let mut answer = String::new();
        let _ = stream.read_to_string(&mut answer);
        answer
    }

    fn echo() -> Server {
        let handler = |r: &Request| Reply {
            status: 200,
            text: format!(
                "{} {} {:?} {:?} {}",
                r.method,
                r.path,
                r.query("a"),
                r.header("x-test"),
                String::from_utf8_lossy(&r.body)
            ),
        };
        Server::start(0, Arc::new(handler)).unwrap()
    }

    #[test]
    fn takes_requests() {
        let server = echo();
        assert!(server.address().ip().is_loopback());
        let answer = ask(
            server.address(),
            "GET /back?a=1%2F2+3&b=x HTTP/1.1\r\nX-Test: hi\r\n\r\n",
        );
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
        assert!(
            answer.ends_with("GET /back Some(\"1/2 3\") Some(\"hi\") "),
            "{answer}"
        );
        let answer = ask(
            server.address(),
            "POST /hook HTTP/1.1\r\nContent-Length: 4\r\n\r\nbody",
        );
        assert!(answer.ends_with(" body"), "{answer}");
        let answer = ask(
            server.address(),
            "POST /hook HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nbod\r\n1;x\r\ny\r\n0\r\n\r\n",
        );
        assert!(answer.ends_with(" body"), "{answer}");
    }

    #[test]
    fn refuses_what_is_too_much() {
        let server = echo();
        let long = format!("POST / HTTP/1.1\r\nContent-Length: {}\r\n\r\n", BODY + 1);
        assert!(ask(server.address(), &long).starts_with("HTTP/1.1 413 "));
        let bad = "POST / HTTP/1.1\r\nContent-Length: x\r\n\r\n";
        assert!(ask(server.address(), bad).starts_with("HTTP/1.1 400 "));
        // The port is free again afterwards.
        let address = server.address();
        drop(server);
        assert!(TcpListener::bind(address).is_ok());
    }

    #[test]
    fn decodes() {
        assert_eq!(decode("%C3%BC+%2B%"), "ü +%");
        assert_eq!(decode("100%zz"), "100%zz");
    }
}
