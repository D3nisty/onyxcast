//! A minimal RTMP server on 127.0.0.1 for the streaming tests: it takes
//! publishers (handshake, connect, createStream, publish), counts their
//! video and audio messages and can refuse or drop them. Nothing is
//! played, and only kept if asked for ([`RtmpServer::keep`]). Written from
//! Adobe's RTMP 1.0, AMF0 and FLV specifications.

// Every test uses some of it.
#![allow(dead_code)]

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// What one publisher sent.
#[derive(Debug, Clone, Default)]
pub struct Publisher {
    pub app: String,
    pub key: String,
    pub video: usize,
    pub audio: usize,
    /// The H.264 and AAC sequence headers came before any media.
    pub headers: bool,
    /// The first video frame was a keyframe, so a player can start.
    pub starts_with_keyframe: bool,
    /// Timestamps never went backwards by more than B-frame reordering.
    pub steady: bool,
    /// The video's width and height, from the H.264 header.
    pub size: Option<(u32, u32)>,
    /// Still connected.
    pub open: bool,
}

#[derive(Default)]
struct State {
    publishers: Vec<Publisher>,
    sockets: Vec<TcpStream>,
    /// Where the media goes, if it is kept.
    file: Option<std::fs::File>,
}

pub struct RtmpServer {
    port: u16,
    state: Arc<Mutex<State>>,
    refuse: Arc<AtomicBool>,
    closing: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

impl RtmpServer {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let state = Arc::<Mutex<State>>::default();
        let refuse = Arc::<AtomicBool>::default();
        let closing = Arc::<AtomicBool>::default();
        let thread = std::thread::spawn({
            let (state, refuse, closing) = (state.clone(), refuse.clone(), closing.clone());
            move || {
                for socket in listener.incoming() {
                    if closing.load(Ordering::SeqCst) {
                        return;
                    }
                    let Ok(socket) = socket else { continue };
                    let index = {
                        let mut state = lock(&state);
                        state.sockets.push(socket.try_clone().unwrap());
                        state.publishers.push(Publisher {
                            steady: true,
                            open: true,
                            ..Publisher::default()
                        });
                        state.publishers.len() - 1
                    };
                    let (state, refuse) = (state.clone(), refuse.clone());
                    std::thread::spawn(move || {
                        let _ = serve(&socket, &state, index, refuse.load(Ordering::SeqCst));
                        lock(&state).publishers[index].open = false;
                        let _ = socket.shutdown(Shutdown::Both);
                    });
                }
            }
        });
        Self {
            port,
            state,
            refuse,
            closing,
            thread: Some(thread),
        }
    }

    pub fn url(&self) -> String {
        format!("rtmp://127.0.0.1:{}/live", self.port)
    }

    /// Every publisher so far, in the order they connected.
    pub fn publishers(&self) -> Vec<Publisher> {
        lock(&self.state).publishers.clone()
    }

    /// The latest publisher's video messages.
    pub fn video(&self) -> usize {
        self.publishers().last().map_or(0, |p| p.video)
    }

    /// Writes what the next publisher sends to `path`, as an FLV file; call
    /// it before one connects.
    pub fn keep(&self, path: &std::path::Path) {
        let mut file = std::fs::File::create(path).unwrap();
        // Audio and video; the header is 9 bytes, the tag before is 0.
        file.write_all(b"FLV\x01\x05\0\0\0\x09\0\0\0\0").unwrap();
        lock(&self.state).file = Some(file);
    }

    /// From now on, publishing is answered with "bad name", as a platform
    /// does with a wrong stream key.
    pub fn refuse_keys(&self, refuse: bool) {
        self.refuse.store(refuse, Ordering::SeqCst);
    }

    /// Cuts every connection, as a network dropout does.
    pub fn drop_connections(&self) {
        for socket in lock(&self.state).sockets.drain(..) {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    /// Goes away for good: cuts the connections and stops listening.
    pub fn close(&mut self) {
        if let Some(thread) = self.thread.take() {
            self.closing.store(true, Ordering::SeqCst);
            // Wakes the accept loop.
            let _ = TcpStream::connect(("127.0.0.1", self.port));
            let _ = thread.join();
        }
        self.drop_connections();
    }
}

impl Drop for RtmpServer {
    fn drop(&mut self) {
        self.close();
    }
}

struct Message {
    kind: u8,
    time: u32,
    stream: u32,
    body: Vec<u8>,
}

/// A chunk stream's state between chunks (RTMP 5.3).
#[derive(Default, Clone)]
struct ChunkStream {
    time: u32,
    delta: u32,
    length: usize,
    kind: u8,
    stream: u32,
    extended: bool,
    body: Vec<u8>,
}

struct Chunks<'a> {
    socket: &'a TcpStream,
    size: usize,
    streams: std::collections::HashMap<u32, ChunkStream>,
}

impl Chunks<'_> {
    fn bytes<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut buf = [0; N];
        self.socket.read_exact(&mut buf)?;
        Ok(buf)
    }

    fn u24(&mut self) -> io::Result<u32> {
        let [a, b, c] = self.bytes()?;
        Ok(u32::from_be_bytes([0, a, b, c]))
    }

    /// The next whole message.
    fn next(&mut self) -> io::Result<Message> {
        loop {
            let [first] = self.bytes()?;
            let format = first >> 6;
            let id = match first & 0x3F {
                0 => 64 + u32::from(self.bytes::<1>()?[0]),
                1 => {
                    let [low, high] = self.bytes()?;
                    64 + u32::from(low) + 256 * u32::from(high)
                }
                id => u32::from(id),
            };
            let mut stream = self.streams.remove(&id).unwrap_or_default();
            let mut time = 0;
            if format < 3 {
                time = self.u24()?;
                stream.extended = time == 0xFF_FFFF;
            }
            if format < 2 {
                stream.length = self.u24()? as usize;
                stream.kind = self.bytes::<1>()?[0];
            }
            if format == 0 {
                stream.stream = u32::from_le_bytes(self.bytes()?);
            }
            if stream.extended {
                let extended = u32::from_be_bytes(self.bytes()?);
                if format < 3 {
                    time = extended;
                }
            }
            if stream.body.is_empty() {
                match format {
                    0 => {
                        stream.time = time;
                        stream.delta = 0;
                    }
                    1 | 2 => {
                        stream.delta = time;
                        stream.time = stream.time.wrapping_add(time);
                    }
                    _ => stream.time = stream.time.wrapping_add(stream.delta),
                }
            }
            let start = stream.body.len();
            let end = stream.length.min(start + self.size);
            stream.body.resize(end, 0);
            self.socket.read_exact(&mut stream.body[start..end])?;
            let done = end == stream.length;
            let message = done.then(|| Message {
                kind: stream.kind,
                time: stream.time,
                stream: stream.stream,
                body: std::mem::take(&mut stream.body),
            });
            self.streams.insert(id, stream);
            if let Some(message) = message {
                return Ok(message);
            }
        }
    }
}

/// Sends a message in chunks of the default 128 bytes.
fn send(mut socket: &TcpStream, kind: u8, stream: u32, body: &[u8]) -> io::Result<()> {
    let mut out = vec![3, 0, 0, 0];
    out.extend_from_slice(&u32::try_from(body.len()).unwrap().to_be_bytes()[1..]);
    out.push(kind);
    out.extend_from_slice(&stream.to_le_bytes());
    for (i, chunk) in body.chunks(128).enumerate() {
        if i > 0 {
            out.push(0xC3);
        }
        out.extend_from_slice(chunk);
    }
    socket.write_all(&out)
}

/// The AMF0 values the server needs; objects only as their strings.
#[derive(Debug, Clone, PartialEq)]
enum Amf {
    Number(f64),
    Text(String),
    Object(Vec<(String, Amf)>),
    Other,
}

fn take<'a>(data: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = data.split_at_checked(n)?;
    *data = tail;
    Some(head)
}

fn text(data: &mut &[u8]) -> Option<String> {
    let len = take(data, 2)?;
    let len = usize::from(u16::from_be_bytes([len[0], len[1]]));
    Some(String::from_utf8_lossy(take(data, len)?).into_owned())
}

fn value(data: &mut &[u8]) -> Option<Amf> {
    Some(match take(data, 1)?[0] {
        0 => Amf::Number(f64::from_be_bytes(take(data, 8)?.try_into().ok()?)),
        1 => {
            take(data, 1)?;
            Amf::Other
        }
        2 => Amf::Text(text(data)?),
        marker @ (3 | 8) => {
            if marker == 8 {
                take(data, 4)?;
            }
            let mut fields = Vec::new();
            loop {
                let name = text(data)?;
                if name.is_empty() {
                    // The end marker, 9.
                    take(data, 1)?;
                    break;
                }
                fields.push((name, value(data)?));
            }
            Amf::Object(fields)
        }
        _ => Amf::Other,
    })
}

fn values(mut data: &[u8]) -> Vec<Amf> {
    std::iter::from_fn(|| value(&mut data)).collect()
}

fn write_text(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&u16::try_from(text.len()).unwrap().to_be_bytes());
    out.extend_from_slice(text.as_bytes());
}

/// The picture's size from an AVC decoder configuration record (ISO/IEC
/// 14496-15), which holds a sequence parameter set (H.264, 7.3.2.1.1).
fn picture_size(record: &[u8]) -> Option<(u32, u32)> {
    let length = usize::from(u16::from_be_bytes([*record.get(6)?, *record.get(7)?]));
    // Without the bytes that keep a start code from showing up inside.
    let mut sps: Vec<u8> = Vec::new();
    for &byte in record.get(8..8 + length)? {
        if byte != 3 || !sps.ends_with(&[0, 0]) {
            sps.push(byte);
        }
    }
    let profile = *sps.get(1)?;
    let mut at = 32;
    let mut bit = || {
        let bit = sps.get(at / 8)? >> (7 - at % 8) & 1;
        at += 1;
        Some(u32::from(bit))
    };
    let mut number = |bits: u32| (0..bits).try_fold(0, |n, _| Some(n << 1 | bit()?));
    // Exp-Golomb: as many bits after the first 1 as zeroes before it.
    let ue = |number: &mut dyn FnMut(u32) -> Option<u32>| {
        let mut zeroes = 0;
        while number(1)? == 0 {
            zeroes += 1;
        }
        Some((1 << zeroes) - 1 + number(zeroes)?)
    };
    ue(&mut number)?;
    let mut chroma = 1;
    if [100, 110, 122, 244].contains(&profile) {
        chroma = ue(&mut number)?;
        if chroma == 3 {
            number(1)?;
        }
        ue(&mut number)?;
        ue(&mut number)?;
        number(1)?;
        if number(1)? == 1 {
            return None;
        }
    }
    ue(&mut number)?;
    match ue(&mut number)? {
        0 => {
            ue(&mut number)?;
        }
        1 => return None,
        _ => {}
    }
    ue(&mut number)?;
    number(1)?;
    let width = (ue(&mut number)? + 1) * 16;
    let map = (ue(&mut number)? + 1) * 16;
    let frames_only = number(1)?;
    if frames_only == 0 {
        number(1)?;
    }
    number(1)?;
    let mut crop = [0; 4];
    if number(1)? == 1 {
        for side in &mut crop {
            *side = ue(&mut number)?;
        }
    }
    let (sx, sy) = match chroma {
        1 => (2, 2),
        2 => (2, 1),
        _ => (1, 1),
    };
    let (sy, height) = (sy * (2 - frames_only), map * (2 - frames_only));
    Some((
        width - sx * (crop[0] + crop[1]),
        height - sy * (crop[2] + crop[3]),
    ))
}

/// A command message: its name, transaction, then null and `last` (a
/// stream id) or an info object with `level` and `code`.
fn command(name: &str, transaction: f64, last: Result<f64, (&str, &str)>) -> Vec<u8> {
    let mut out = vec![2];
    write_text(&mut out, name);
    out.push(0);
    out.extend_from_slice(&transaction.to_be_bytes());
    out.push(5);
    match last {
        Ok(number) => {
            out.push(0);
            out.extend_from_slice(&number.to_be_bytes());
        }
        Err((level, code)) => {
            out.push(3);
            for (key, value) in [("level", level), ("code", code), ("description", code)] {
                write_text(&mut out, key);
                out.push(2);
                write_text(&mut out, value);
            }
            out.extend_from_slice(&[0, 0, 9]);
        }
    }
    out
}

fn serve(mut socket: &TcpStream, state: &Mutex<State>, me: usize, refuse: bool) -> io::Result<()> {
    socket.set_read_timeout(Some(Duration::from_secs(30)))?;
    // Handshake: version and 1536 bytes each way, then each other's echo.
    let mut hello = [0; 1537];
    socket.read_exact(&mut hello)?;
    let mut answer = vec![3];
    answer.extend_from_slice(&[0; 1536]);
    answer.extend_from_slice(&hello[1..]);
    socket.write_all(&answer)?;
    socket.read_exact(&mut [0; 1536])?;

    let mut chunks = Chunks {
        socket,
        size: 128,
        streams: Default::default(),
    };
    let (mut video_header, mut audio_header, mut last_time) = (false, false, 0);
    loop {
        let message = chunks.next()?;
        let body = &message.body;
        if matches!(message.kind, 8 | 9)
            && let Some(file) = &mut lock(state).file
        {
            let length = u32::try_from(body.len()).unwrap();
            let time = message.time.to_be_bytes();
            let mut tag = vec![message.kind];
            tag.extend_from_slice(&length.to_be_bytes()[1..]);
            tag.extend_from_slice(&[time[1], time[2], time[3], time[0], 0, 0, 0]);
            tag.extend_from_slice(body);
            tag.extend_from_slice(&(length + 11).to_be_bytes());
            file.write_all(&tag)?;
        }
        match message.kind {
            1 if body.len() >= 4 => {
                chunks.size = u32::from_be_bytes(body[..4].try_into().unwrap()) as usize;
            }
            20 => {
                let args = values(body);
                let (Some(Amf::Text(name)), Some(&Amf::Number(transaction))) =
                    (args.first(), args.get(1))
                else {
                    continue;
                };
                match name.as_str() {
                    "connect" => {
                        if let Some(Amf::Object(fields)) = args.get(2) {
                            let app = fields.iter().find(|(name, _)| name == "app");
                            if let Some((_, Amf::Text(app))) = app {
                                lock(state).publishers[me].app.clone_from(app);
                            }
                        }
                        send(socket, 5, 0, &2_500_000u32.to_be_bytes())?;
                        let ok = ("status", "NetConnection.Connect.Success");
                        send(socket, 20, 0, &command("_result", transaction, Err(ok)))?;
                    }
                    "createStream" => {
                        send(socket, 20, 0, &command("_result", transaction, Ok(1.0)))?;
                    }
                    "publish" => {
                        if let Some(Amf::Text(key)) = args.get(3) {
                            lock(state).publishers[me].key.clone_from(key);
                        }
                        let status = if refuse {
                            ("error", "NetStream.Publish.BadName")
                        } else {
                            ("status", "NetStream.Publish.Start")
                        };
                        let stream = message.stream;
                        send(socket, 20, stream, &command("onStatus", 0.0, Err(status)))?;
                    }
                    _ => {}
                }
            }
            // FLV tags: H.264 has 7 in the low half of the first byte, AAC 10
            // in the high half; a second byte of 0 is the sequence header.
            9 if body.len() > 2 && body[0] & 0x0F == 7 => {
                let publisher = &mut lock(state).publishers[me];
                if body[1] == 0 {
                    video_header = true;
                    publisher.size = body.get(5..).and_then(picture_size);
                } else {
                    if publisher.video == 0 {
                        publisher.starts_with_keyframe = body[0] >> 4 == 1;
                        publisher.headers = video_header && audio_header;
                    }
                    publisher.video += 1;
                }
                publisher.steady &= message.time.saturating_add(200) >= last_time;
                last_time = last_time.max(message.time);
            }
            8 if body.len() > 2 && body[0] >> 4 == 10 => {
                if body[1] == 0 {
                    audio_header = true;
                } else {
                    lock(state).publishers[me].audio += 1;
                }
            }
            _ => {}
        }
    }
}
