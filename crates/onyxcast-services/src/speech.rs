//! The files for live captions (`docs/concept.md` §5.33): the recognition
//! library and a model per language, downloaded when the user asks for it.
//!
//! What is downloaded is fixed by its SHA-256: another file under the same
//! address is refused, and the files are checked again each time before
//! they are used. sherpa-onnx (Apache-2.0) comes from its own NuGet
//! package, the models (Kroko ASR, CC BY-SA) from their Hugging Face
//! repositories at a fixed revision.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use ring::digest::{Context, SHA256};

/// Asked for at a time. A piece has a time limit, so a line that died is
/// noticed, and what came until then is kept.
const PIECE: u64 = 4 * 1024 * 1024;
const PIECE_TIME: Duration = Duration::from_secs(60);
/// Pieces in a row that may bring nothing.
const TRIES: u32 = 3;
/// How often the progress is told.
const TELL_EVERY: Duration = Duration::from_millis(200);

/// Set to a loopback address, a debug build takes the files from there.
#[cfg(debug_assertions)]
const MOCK: &str = "ONYXCAST_SPEECH_MOCK";

struct Item {
    name: &'static str,
    size: u64,
    sha256: &'static str,
}

const ENGINE_DIR: &str = "engine-2.0.4";
// The package of this system; each has its own libraries.
#[cfg(windows)]
mod engine {
    use super::Item;

    pub const URL: &str = "https://api.nuget.org/v3-flatcontainer/org.k2fsa.sherpa.onnx.runtime.win-x64/2.0.4/org.k2fsa.sherpa.onnx.runtime.win-x64.2.0.4.nupkg";
    /// A zip file.
    pub const PACKAGE: Item = Item {
        name: "engine.nupkg",
        size: 9_050_858,
        sha256: "0be6ec94ff038281433a58a7f88d28f44efd33f6b2e7d72d2200e02df3f7d40d",
    };
    pub const FOLDER: &str = "runtimes/win-x64/native/";
    pub const FILES: [Item; 2] = [
        Item {
            name: "onnxruntime.dll",
            size: 17_799_168,
            sha256: "7f66f939a881baf4f46a2216496798edf4a1429878b646d12674aa62f27d8a25",
        },
        Item {
            name: "sherpa-onnx-c-api.dll",
            size: 5_864_960,
            sha256: "ed3560d8abd22766f97c873c00e51701fa92be2a2b9a20646e21a8cde681fb6a",
        },
    ];
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod engine {
    use super::Item;

    pub const URL: &str = "https://api.nuget.org/v3-flatcontainer/org.k2fsa.sherpa.onnx.runtime.osx-arm64/2.0.4/org.k2fsa.sherpa.onnx.runtime.osx-arm64.2.0.4.nupkg";
    /// A zip file.
    pub const PACKAGE: Item = Item {
        name: "engine.nupkg",
        size: 10_642_702,
        sha256: "25f092730705c8d9f8edbab94d18a8984c938675f4410d97b2652929f94f7b77",
    };
    pub const FOLDER: &str = "runtimes/osx-arm64/native/";
    pub const FILES: [Item; 2] = [
        Item {
            name: "libonnxruntime.dylib",
            size: 29_006_384,
            sha256: "b0613d0ae53199a83b05fa48e169211498e9d40d54beaa372068ebe5ec5b0929",
        },
        Item {
            name: "libsherpa-onnx-c-api.dylib",
            size: 7_013_208,
            sha256: "90cd8573438f4e84134d8930843e7fbb0c99ecd0395021cb4983f78c1a1c99a5",
        },
    ];
}

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
mod engine {
    use super::Item;

    pub const URL: &str = "https://api.nuget.org/v3-flatcontainer/org.k2fsa.sherpa.onnx.runtime.osx-x64/2.0.4/org.k2fsa.sherpa.onnx.runtime.osx-x64.2.0.4.nupkg";
    /// A zip file.
    pub const PACKAGE: Item = Item {
        name: "engine.nupkg",
        size: 11_891_886,
        sha256: "a05fa6501b3536d9360af9b8496019286f7f7b96e1a5a9f70fe8f17438260e70",
    };
    pub const FOLDER: &str = "runtimes/osx-x64/native/";
    pub const FILES: [Item; 2] = [
        Item {
            name: "libonnxruntime.dylib",
            size: 32_315_856,
            sha256: "2bf27180c09e6fd3f407c9ab25205ebf1ff95f2d53bfa35e35409b5849e0ac70",
        },
        Item {
            name: "libsherpa-onnx-c-api.dylib",
            size: 7_473_632,
            sha256: "76320176b87407da9c2900bf5e70ca34527150bf4fe6f436bbfbaff258162799",
        },
    ];
}

struct Model {
    /// The language, as in the captions' settings.
    key: &'static str,
    dir: &'static str,
    url: &'static str,
    files: [Item; 4],
}

const MODELS: [Model; 2] = [
    Model {
        key: "de",
        dir: "de-kroko-2025-08-06",
        url: "https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-de-kroko-2025-08-06/resolve/887db3d083240198c2d2b99fb66cfcfe6948ced8/",
        files: [
            Item {
                name: "encoder.onnx",
                size: 70_091_557,
                sha256: "6e83993d6967ec7a3498b055b7e85ace85b5d64d1b1e8773cb29a43a11f5edb5",
            },
            Item {
                name: "decoder.onnx",
                size: 617_489,
                sha256: "94a29592b403c53fa2231b478637da1ab4abcef7f5e46e432098416a4a3ed562",
            },
            Item {
                name: "joiner.onnx",
                size: 336_817,
                sha256: "28356bff070aea51ab1d725a3278e81d19f9300f860d3248a7014292264df15a",
            },
            Item {
                name: "tokens.txt",
                size: 5_606,
                sha256: "86e8370994ff2c01149ba8c4f8709aa93cdc18914b27a717e291e96faf39a6eb",
            },
        ],
    },
    Model {
        key: "en",
        dir: "en-kroko-2025-08-06",
        url: "https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-en-kroko-2025-08-06/resolve/572aaf4e2e0c603c3fc2a574d096e755a178faa1/",
        files: [
            Item {
                name: "encoder.onnx",
                size: 70_092_599,
                sha256: "d4881c57449d581e0770fd53fa66c2fdc6cd167d92ece7c715e603defc96d9d4",
            },
            Item {
                name: "decoder.onnx",
                size: 617_488,
                sha256: "455ba38466fce8d5a57e7db68a323b684079ca4d9e1dd93a740d9b2429aae3b1",
            },
            Item {
                name: "joiner.onnx",
                size: 336_817,
                sha256: "d406f616736350e2a7df3e39398b78eb2fc1a2ca6973a19d3853fa3227e25b52",
            },
            Item {
                name: "tokens.txt",
                size: 6_310,
                sha256: "396dbeb5f4858875690716084f54e90d339679d0ba3e6b5b584f3d7589254d2d",
            },
        ],
    },
];

/// The page about the speech model for language `key`, with its licence.
pub fn speech_model_page(key: &str) -> Option<String> {
    let (page, _) = model(key)?.url.split_once("/resolve/")?;
    Some(page.to_owned())
}

fn model(key: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.key == key)
}

/// The checked files for a language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeechPaths {
    /// The folder with the library's files.
    pub library_dir: PathBuf,
    pub encoder: PathBuf,
    pub decoder: PathBuf,
    pub joiner: PathBuf,
    pub tokens: PathBuf,
}

/// How a download is getting on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechDownload {
    /// Bytes so far, and all there are.
    Running {
        done: u64,
        total: u64,
    },
    Done,
    Cancelled,
    Failed(String),
}

/// A running download; it goes on when this is dropped.
#[derive(Debug, Clone, Default)]
pub struct DownloadHandle(Arc<AtomicBool>);

impl DownloadHandle {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Why a download ended early.
enum Stop {
    Cancelled,
    Failed(String),
}

impl From<std::io::Error> for Stop {
    fn from(error: std::io::Error) -> Self {
        Self::Failed(tr!("The files could not be saved: {0}", error))
    }
}

/// The folder with the downloaded files.
#[derive(Debug, Clone)]
pub struct SpeechStore {
    dir: PathBuf,
}

impl SpeechStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// Whether everything for the language `key` is there; a quick look,
    /// not the check before use.
    pub fn is_installed(&self, key: &str) -> bool {
        model(key).is_some_and(|m| self.missing(m) == 0)
    }

    /// How much is to be downloaded for the language `key`, in bytes.
    pub fn download_size(&self, key: &str) -> u64 {
        model(key).map_or(0, |m| self.missing(m))
    }

    /// How much space the language `key` takes, without the library.
    pub fn installed_size(&self, key: &str) -> u64 {
        model(key).map_or(0, |m| m.files.iter().map(|f| f.size).sum())
    }

    fn missing(&self, model: &Model) -> u64 {
        let dir = self.dir.join(model.dir);
        let files: u64 = (model.files.iter())
            .filter(|f| !has_size(&dir, f))
            .map(|f| f.size)
            .sum();
        files
            + if self.has_engine() {
                0
            } else {
                engine::PACKAGE.size
            }
    }

    fn has_engine(&self) -> bool {
        let dir = self.dir.join(ENGINE_DIR);
        engine::FILES.iter().all(|f| has_size(&dir, f))
    }

    /// The files for the language `key`, read through and compared with
    /// what they have to be: the library ends the whole program over some
    /// kinds of damage.
    pub fn check(&self, key: &str) -> Result<SpeechPaths, String> {
        let model = model(key)
            .filter(|_| self.is_installed(key))
            .ok_or_else(|| tr!("The speech model for this language is not downloaded yet"))?;
        let (library, dir) = (self.dir.join(ENGINE_DIR), self.dir.join(model.dir));
        let intact = |dir: &Path, files: &[Item]| files.iter().all(|f| is_intact(dir, f));
        if !intact(&library, &engine::FILES) || !intact(&dir, &model.files) {
            return Err(tr!("The speech model is damaged; delete it and download it again").into());
        }
        let [encoder, decoder, joiner, tokens] = model.files.each_ref().map(|f| dir.join(f.name));
        Ok(SpeechPaths {
            library_dir: library,
            encoder,
            decoder,
            joiner,
            tokens,
        })
    }

    /// Downloads what is missing for the language `key` on a thread of its
    /// own, telling `on` how it goes.
    pub fn download(
        &self,
        key: &str,
        on: impl Fn(SpeechDownload) + Send + 'static,
    ) -> DownloadHandle {
        let handle = DownloadHandle::default();
        let (store, key, cancel) = (self.clone(), key.to_owned(), handle.clone());
        std::thread::spawn(move || {
            let result = Source::new().and_then(|source| store.fetch(&source, &key, &cancel, &on));
            on(match result {
                Ok(()) => {
                    log::info!("captions: the {key:?} model is downloaded");
                    SpeechDownload::Done
                }
                Err(Stop::Cancelled) => SpeechDownload::Cancelled,
                Err(Stop::Failed(why)) => {
                    log::warn!("captions: the {key:?} model could not be downloaded: {why}");
                    SpeechDownload::Failed(why)
                }
            });
        });
        handle
    }

    fn fetch(
        &self,
        source: &Source,
        key: &str,
        cancel: &DownloadHandle,
        on: &dyn Fn(SpeechDownload),
    ) -> Result<(), Stop> {
        let Some(model) = model(key) else {
            return Err(Stop::Failed(format!("no model for {key:?}")));
        };
        let mut progress = Progress {
            done: 0,
            total: self.missing(model),
            told: None,
            on,
        };
        progress.tell();
        if !self.has_engine() {
            let dir = self.dir.join(ENGINE_DIR);
            fs::create_dir_all(&dir)?;
            let mut package = Vec::new();
            source.fetch(
                engine::URL,
                "",
                &engine::PACKAGE,
                &mut package,
                cancel,
                &mut progress,
            )?;
            for file in &engine::FILES {
                let bytes = unzip(
                    &package,
                    &format!("{}{}", engine::FOLDER, file.name),
                    file.size,
                )
                .filter(|bytes| hash(bytes) == file.sha256)
                .ok_or_else(|| Stop::Failed(damaged()))?;
                let part = part(&dir, file);
                fs::write(&part, bytes)?;
                fs::rename(&part, dir.join(file.name))?;
            }
        }
        let dir = self.dir.join(model.dir);
        fs::create_dir_all(&dir)?;
        for file in &model.files {
            if has_size(&dir, file) {
                continue;
            }
            let url = format!("{}{}", model.url, file.name);
            let part = part(&dir, file);
            let fetched = File::create(&part).map_err(Stop::from).and_then(|mut out| {
                source.fetch(&url, key, file, &mut out, cancel, &mut progress)?;
                Ok(out.sync_all()?)
            });
            if let Err(stop) = fetched {
                let _ = fs::remove_file(&part);
                return Err(stop);
            }
            fs::rename(&part, dir.join(file.name))?;
        }
        Ok(())
    }

    /// Deletes the model for the language `key`, and the library with the
    /// last one. The library stays while the program has it loaded.
    pub fn delete(&self, key: &str) -> std::io::Result<()> {
        let Some(model) = model(key) else {
            return Ok(());
        };
        let dir = self.dir.join(model.dir);
        if dir.is_dir() {
            fs::remove_dir_all(dir)?;
        }
        if !MODELS.iter().any(|m| self.dir.join(m.dir).is_dir()) {
            let _ = fs::remove_dir_all(self.dir.join(ENGINE_DIR));
            // Only if nothing else is in it.
            let _ = fs::remove_dir(&self.dir);
        }
        Ok(())
    }
}

struct Progress<'a> {
    done: u64,
    total: u64,
    told: Option<Instant>,
    on: &'a dyn Fn(SpeechDownload),
}

impl Progress<'_> {
    fn add(&mut self, bytes: u64) {
        self.done += bytes;
        if self.told.is_none_or(|t| t.elapsed() >= TELL_EVERY) {
            self.tell();
        }
    }

    fn tell(&mut self) {
        self.told = Some(Instant::now());
        (self.on)(SpeechDownload::Running {
            done: self.done,
            total: self.total,
        });
    }
}

/// Where the files come from.
struct Source {
    agent: ureq::Agent,
    /// The mock server's address.
    mock: Option<String>,
}

impl Source {
    #[cfg(debug_assertions)]
    fn new() -> Result<Self, Stop> {
        let mock = std::env::var_os(MOCK).map(|v| v.to_string_lossy().trim().to_owned());
        match mock.filter(|m| !m.is_empty()) {
            Some(mock) => {
                (crate::twitch::mock::loopback(MOCK, &mock).map_err(Stop::Failed)).map(Self::local)
            }
            None => Ok(Self::real()),
        }
    }

    #[cfg(not(debug_assertions))]
    fn new() -> Result<Self, Stop> {
        Ok(Self::real())
    }

    fn real() -> Self {
        Self {
            agent: crate::net::agent(),
            mock: None,
        }
    }

    #[cfg(debug_assertions)]
    fn local(base: String) -> Self {
        Self {
            agent: crate::net::local_agent(),
            mock: Some(base),
        }
    }

    /// Writes the file at `url` to `out`, a piece at a time, and checks it.
    fn fetch(
        &self,
        url: &str,
        folder: &str,
        file: &Item,
        out: &mut dyn Write,
        cancel: &DownloadHandle,
        progress: &mut Progress<'_>,
    ) -> Result<(), Stop> {
        let url = match &self.mock {
            Some(base) if folder.is_empty() => format!("{base}/{}", file.name),
            Some(base) => format!("{base}/{folder}/{}", file.name),
            None => url.to_owned(),
        };
        let mut hash = Context::new(&SHA256);
        let mut at = 0;
        let mut failed = 0;
        while at < file.size {
            if cancel.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            let end = (at + PIECE).min(file.size);
            let before = at;
            let piece = self.piece(&url, at, end, &mut |bytes| {
                if cancel.is_cancelled() {
                    return Err(Stop::Cancelled);
                }
                out.write_all(bytes)?;
                hash.update(bytes);
                at += bytes.len() as u64;
                progress.add(bytes.len() as u64);
                Ok(())
            });
            match piece {
                Ok(()) => failed = 0,
                Err(Lost::Stop(stop)) => return Err(stop),
                Err(Lost::Line(why)) => {
                    failed = if at > before { 1 } else { failed + 1 };
                    if failed >= TRIES {
                        return Err(Stop::Failed(why));
                    }
                    log::info!("captions: the download was interrupted at {at}; going on");
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
        }
        progress.tell();
        if hex(hash.finish().as_ref()) != file.sha256 {
            return Err(Stop::Failed(damaged()));
        }
        Ok(())
    }

    /// The bytes from `from` up to `to`.
    fn piece(
        &self,
        url: &str,
        from: u64,
        to: u64,
        take: &mut dyn FnMut(&[u8]) -> Result<(), Stop>,
    ) -> Result<(), Lost> {
        let line = |e: &ureq::Error| Lost::Line(crate::net::no_answer(e));
        let mut response = (self.agent.get(url))
            .config()
            .timeout_global(Some(PIECE_TIME))
            .build()
            .header("Range", format!("bytes={from}-{}", to - 1))
            // Nobody may pack it: the range is of the file itself.
            .header("Accept-Encoding", "identity")
            .call()
            .map_err(|e| line(&e))?;
        match response.status().as_u16() {
            206 => {}
            // The whole file, so only the start of it is any good.
            200 if from == 0 => {}
            status => {
                return Err(Lost::Line(tr!(
                    "The server did not send the file (HTTP {0})",
                    status
                )));
            }
        }
        let mut body = response.body_mut().as_reader();
        let mut left = (to - from) as usize;
        let mut buffer = vec![0; 64 * 1024];
        while left > 0 {
            let room = left.min(buffer.len());
            let count =
                (body.read(&mut buffer[..room])).map_err(|e| line(&ureq::Error::from(e)))?;
            if count == 0 {
                return Err(Lost::Line(
                    tr!("The connection was lost before the file was complete; try again").into(),
                ));
            }
            take(&buffer[..count]).map_err(Lost::Stop)?;
            left -= count;
        }
        Ok(())
    }
}

/// Why a piece didn't come.
enum Lost {
    /// Worth another try.
    Line(String),
    Stop(Stop),
}

fn damaged() -> String {
    tr!("The downloaded file is not the expected one; nothing was installed").into()
}

fn part(dir: &Path, file: &Item) -> PathBuf {
    dir.join(format!("{}.part", file.name))
}

fn has_size(dir: &Path, file: &Item) -> bool {
    fs::metadata(dir.join(file.name)).is_ok_and(|m| m.is_file() && m.len() == file.size)
}

fn is_intact(dir: &Path, file: &Item) -> bool {
    let read = || -> std::io::Result<String> {
        let mut input = File::open(dir.join(file.name))?;
        let mut hash = Context::new(&SHA256);
        let mut buffer = vec![0; 256 * 1024];
        loop {
            match input.read(&mut buffer)? {
                0 => return Ok(hex(hash.finish().as_ref())),
                count => hash.update(&buffer[..count]),
            }
        }
    };
    read().is_ok_and(|hash| hash == file.sha256)
}

fn hash(bytes: &[u8]) -> String {
    hex(ring::digest::digest(&SHA256, bytes).as_ref())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The file `name` in a zip file, at most `limit` bytes. Only what the
/// library's package needs: no ZIP64, no encryption.
fn unzip(zip: &[u8], name: &str, limit: u64) -> Option<Vec<u8>> {
    let u16_at = |at: usize| {
        Some(usize::from(u16::from_le_bytes(
            zip.get(at..at + 2)?.try_into().ok()?,
        )))
    };
    let u32_at =
        |at: usize| Some(u32::from_le_bytes(zip.get(at..at + 4)?.try_into().ok()?) as usize);
    // The end record is last, before a comment of up to 64 KiB.
    let last = zip.len().checked_sub(22)?;
    let end = (last.saturating_sub(0xFFFF)..=last)
        .rev()
        .find(|&at| zip[at..].starts_with(b"PK\x05\x06"))?;
    let mut at = u32_at(end + 16)?;
    for _ in 0..u16_at(end + 10)? {
        if !zip.get(at..)?.starts_with(b"PK\x01\x02") {
            return None;
        }
        let (method, packed) = (u16_at(at + 10)?, u32_at(at + 20)?);
        let (length, extra, comment) = (u16_at(at + 28)?, u16_at(at + 30)?, u16_at(at + 32)?);
        if zip.get(at + 46..at + 46 + length)? == name.as_bytes() {
            let local = u32_at(at + 42)?;
            let start = local + 30 + u16_at(local + 26)? + u16_at(local + 28)?;
            let data = zip.get(start..start.checked_add(packed)?)?;
            return match method {
                0 => Some(data.to_vec()),
                8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, limit as usize).ok(),
                _ => None,
            };
        }
        at += 46 + length + extra + comment;
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader};
    use std::net::TcpListener;
    use std::sync::Mutex;

    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("onyxcast-speech-ü-{name}-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// A server that sends `file`, ending every connection after `most`
    /// bytes of it. Returns its address and the ranges it was asked for.
    fn serve(file: Vec<u8>, most: usize) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let asked = ranges.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut range = String::new();
                for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                    let line = line.unwrap().to_lowercase();
                    if let Some(value) = line.strip_prefix("range: bytes=") {
                        range = value.to_owned();
                    }
                    if line.is_empty() {
                        break;
                    }
                }
                let (from, to) = range.split_once('-').unwrap();
                let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap());
                asked.lock().unwrap().push(range);
                let head = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    to + 1 - from
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&file[from..(to + 1).min(from + most)]);
            }
        });
        (base, ranges)
    }

    fn item(bytes: &[u8]) -> Item {
        Item {
            name: "file",
            size: bytes.len() as u64,
            sha256: Box::leak(hash(bytes).into_boxed_str()),
        }
    }

    fn fetch(base: String, item: &Item, cancel: &DownloadHandle) -> (Vec<u8>, Result<(), Stop>) {
        let mut out = Vec::new();
        let mut progress = Progress {
            done: 0,
            total: item.size,
            told: None,
            on: &|_| (),
        };
        let result = Source::local(base).fetch("", "de", item, &mut out, cancel, &mut progress);
        (out, result)
    }

    #[test]
    fn an_interrupted_download_goes_on() {
        let file: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let (base, ranges) = serve(file.clone(), 120_000);
        let (out, result) = fetch(base, &item(&file), &DownloadHandle::default());
        assert!(result.is_ok());
        assert_eq!(out, file);
        assert_eq!(
            *ranges.lock().unwrap(),
            ["0-299999", "120000-299999", "240000-299999"]
        );
    }

    #[test]
    fn other_files_and_dead_lines_are_refused() {
        let mut other = item(b"what it should be");
        let (base, _) = serve(b"what somebody put".to_vec(), 100);
        let (_, result) = fetch(base, &other, &DownloadHandle::default());
        assert!(matches!(result, Err(Stop::Failed(why)) if why == damaged()));
        // Nothing comes at all.
        other.size = 50;
        let (base, ranges) = serve(vec![0; 50], 0);
        let (_, result) = fetch(base.clone(), &other, &DownloadHandle::default());
        assert!(matches!(result, Err(Stop::Failed(_))));
        assert_eq!(ranges.lock().unwrap().len(), TRIES as usize);
        let cancel = DownloadHandle::default();
        cancel.cancel();
        let (_, result) = fetch(base, &other, &cancel);
        assert!(matches!(result, Err(Stop::Cancelled)));
    }

    #[test]
    fn nothing_is_there_until_it_is_downloaded() {
        let folder = Folder::new("empty");
        let store = SpeechStore::new(folder.0.join("speech"));
        for key in ["de", "en"] {
            assert!(!store.is_installed(key));
            // The engine differs with the system.
            let model = store.download_size(key) - engine::PACKAGE.size;
            assert_eq!(model / 1_000_000, 71);
            assert!(store.check(key).unwrap_err().contains("not downloaded"));
            store.delete(key).unwrap();
        }
        assert_eq!(store.download_size("fr"), 0);
        // The right size alone isn't enough.
        let model = model("de").unwrap();
        for (dir, files) in [(ENGINE_DIR, &engine::FILES[..]), (model.dir, &model.files)] {
            let dir = store.dir.join(dir);
            fs::create_dir_all(&dir).unwrap();
            for file in files {
                let out = File::create(dir.join(file.name)).unwrap();
                out.set_len(file.size).unwrap();
            }
        }
        assert!(store.is_installed("de"));
        assert_eq!(store.download_size("en") / 1_000_000, 71);
        assert!(store.check("de").unwrap_err().contains("damaged"));
        store.delete("de").unwrap();
        assert!(!store.dir.exists());
    }

    #[test]
    fn reads_stored_and_packed_files() {
        // Two entries, one stored and one deflated.
        let packed = miniz_oxide::deflate::compress_to_vec(b"hello hello hello", 6);
        let mut zip = Vec::new();
        let mut directory = Vec::new();
        for (name, method, data) in [("a/x", 0u16, &b"plain"[..]), ("a/y", 8, &packed)] {
            let offset = zip.len() as u32;
            zip.extend(b"PK\x03\x04");
            zip.extend([0; 14]);
            zip.extend((data.len() as u32).to_le_bytes());
            zip.extend([0; 4]);
            zip.extend((name.len() as u16).to_le_bytes());
            zip.extend(2u16.to_le_bytes());
            zip.extend(name.as_bytes());
            zip.extend([9, 9]);
            zip.extend(data);
            directory.extend(b"PK\x01\x02");
            directory.extend([0; 6]);
            directory.extend(method.to_le_bytes());
            directory.extend([0; 8]);
            directory.extend((data.len() as u32).to_le_bytes());
            directory.extend([0; 4]);
            directory.extend((name.len() as u16).to_le_bytes());
            directory.extend([0; 12]);
            directory.extend(offset.to_le_bytes());
            directory.extend(name.as_bytes());
        }
        let start = zip.len() as u32;
        zip.extend(&directory);
        zip.extend(b"PK\x05\x06");
        zip.extend([0; 6]);
        zip.extend(2u16.to_le_bytes());
        zip.extend((directory.len() as u32).to_le_bytes());
        zip.extend(start.to_le_bytes());
        zip.extend([0; 2]);
        assert_eq!(unzip(&zip, "a/x", 100).unwrap(), b"plain");
        assert_eq!(unzip(&zip, "a/y", 100).unwrap(), b"hello hello hello");
        assert_eq!(unzip(&zip, "a/y", 5), None);
        assert_eq!(unzip(&zip, "a/z", 100), None);
        for length in 0..zip.len() {
            assert_eq!(unzip(&zip[..length], "a/x", 100), None);
        }
    }

    /// The real files, from a folder instead of the net:
    /// `ONYXCAST_SPEECH_MOCK=http://127.0.0.1:8093` with
    /// `node tools/speech-mock.mjs <folder>`.
    #[test]
    #[ignore = "needs tools/speech-mock.mjs with the files"]
    fn downloads_everything() {
        let folder = Folder::new("all");
        let store = SpeechStore::new(folder.0.clone());
        for key in ["de", "en"] {
            let (tx, rx) = std::sync::mpsc::channel();
            let total = store.download_size(key);
            store.download(key, move |state| tx.send(state).unwrap());
            let states: Vec<SpeechDownload> = rx.iter().collect();
            assert_eq!(states.last(), Some(&SpeechDownload::Done));
            assert!(states.contains(&SpeechDownload::Running { done: total, total }));
            let paths = store.check(key).unwrap();
            assert!(paths.library_dir.join(engine::FILES[1].name).is_file());
            assert!(
                !fs::read_dir(paths.encoder.parent().unwrap())
                    .unwrap()
                    .any(|f| f.unwrap().path().extension().is_some_and(|e| e == "part"))
            );
        }
        store.delete("de").unwrap();
        assert!(!store.is_installed("de") && store.is_installed("en"));
    }
}
