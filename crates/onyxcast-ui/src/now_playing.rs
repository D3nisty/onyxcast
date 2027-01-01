//! Now Playing: a source type that shows the song playing in Spotify,
//! YouTube Music, Apple Music, a browser or any other player that tells
//! Windows what it plays (the media keys overlay), as a card with the
//! cover, title, artist, time and a progress bar. No browser and no
//! accounts: Windows' media sessions (GSMTC) give everything. On a Mac
//! Spotify and Music are asked (`mac/players.rs`).
//!
//! One thread watches the media sessions for every Now Playing source;
//! each source has a thread that picks a player and draws its card.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use onyxcast_core::{
    Frame, FrameSink, FrameSource, FrameSourceType, LiveChoices, Setting, SettingsView,
};
use onyxcast_i18n::tr;
use onyxcast_services::{Frames, decode_image};

use crate::draw::{Canvas, Glyphs, Ink, rgba};

/// The libobs type id.
pub(crate) const NOW_PLAYING_SOURCE: &str = onyxcast_core::NOW_PLAYING_SOURCE;

/// How often the media sessions are read.
#[cfg(windows)]
const POLL: Duration = Duration::from_millis(500);
/// Redraws while the card moves (bars, time, fading), and otherwise.
const TICK: Duration = Duration::from_millis(33);
const IDLE: Duration = Duration::from_millis(500);
/// How long the card takes to fade in or out.
const FADE: f32 = 0.4;
/// How long a paused song stays before the card hides (if it hides).
const LINGER: f32 = 5.0;
/// How long a player that paused or vanished keeps the card before another
/// one gets it. Browsers take their session away for a second or two again
/// and again, and the card would jump to another player and back each time.
const HOLD: Duration = Duration::from_secs(3);
/// How long the cover of the song before stays while the new one's is not
/// there yet.
const COVER_WAIT: Duration = Duration::from_secs(2);

/// A song as a media session reports it.
#[derive(Debug, Clone)]
pub(crate) struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// The player's app id, e.g. `Spotify.exe`.
    pub app: String,
    pub cover: Option<Arc<Frames>>,
    pub playing: bool,
    /// Where the song was when it was read, at `at`.
    pub position: Duration,
    /// Zero when the player does not say (live streams).
    pub duration: Duration,
    pub at: Instant,
}

impl Track {
    /// Where the song is at `now`.
    pub(crate) fn position_at(&self, now: Instant) -> Duration {
        let pos = if self.playing {
            self.position + now.saturating_duration_since(self.at)
        } else {
            self.position
        };
        if self.duration.is_zero() {
            pos
        } else {
            pos.min(self.duration)
        }
    }

    /// "Artist – Title".
    fn line(&self) -> String {
        let parts = [self.artist.trim(), self.title.trim()];
        let parts: Vec<&str> = parts.into_iter().filter(|p| !p.is_empty()).collect();
        parts.join(" – ")
    }

    fn is_from(&self, app: &str) -> bool {
        self.app.eq_ignore_ascii_case(app)
    }

    fn same_song(&self, other: &Track) -> bool {
        self.title == other.title
            && self.artist == other.artist
            && self.album == other.album
            && self.app == other.app
    }
}

// --- Watching the media sessions --------------------------------------------------

#[derive(Default)]
struct Watch {
    /// One song per player, the one Windows' media keys go to first.
    state: Mutex<(u64, Arc<Vec<Track>>)>,
    changed: Condvar,
}

impl Watch {
    fn get(&self) -> (u64, Arc<Vec<Track>>) {
        self.state
            .lock()
            .map_or_else(|_| Default::default(), |s| s.clone())
    }

    fn set(&self, tracks: Vec<Track>) {
        let differs = |(a, b): (&Track, &Track)| {
            !a.same_song(b)
                || a.playing != b.playing
                || a.duration != b.duration
                || a.cover.is_some() != b.cover.is_some()
                || a.position_at(b.at).abs_diff(b.position) > Duration::from_millis(1500)
        };
        if let Ok(mut state) = self.state.lock() {
            let old = &state.1;
            if old.len() == tracks.len() && !old.iter().zip(&tracks).any(differs) {
                return;
            }
            state.0 += 1;
            state.1 = Arc::new(tracks);
        }
        self.changed.notify_all();
    }

    fn wait(&self, version: u64, timeout: Duration) {
        if let Ok(state) = self.state.lock() {
            let _ = self
                .changed
                .wait_timeout_while(state, timeout, |s| s.0 == version);
        }
    }
}

/// The session watcher, started with the first Now Playing source.
fn watch() -> &'static Arc<Watch> {
    static WATCH: OnceLock<Arc<Watch>> = OnceLock::new();
    WATCH.get_or_init(|| {
        let watch = Arc::new(Watch::default());
        let w = watch.clone();
        let _ = std::thread::Builder::new()
            .name("Now Playing".into())
            .spawn(move || sessions::run(&w));
        watch
    })
}

/// The song that plays now, for the chat bot. The first call starts the
/// watcher, so it has none yet.
pub(crate) fn song() -> Option<String> {
    let (_, tracks) = watch().get();
    let track = tracks.iter().find(|track| track.playing)?;
    Some(track.line()).filter(|line| !line.is_empty())
}

/// What plays, for the in-game overlay.
#[derive(Default)]
pub(crate) struct Listener(Pick);

impl Listener {
    /// The song in the player `app`, empty for any; empty if there is none.
    pub(crate) fn line(&mut self, app: &str) -> String {
        self.line_of(&watch().get().1, app, Instant::now())
    }

    fn line_of(&mut self, tracks: &[Track], app: &str, now: Instant) -> String {
        let track = self.0.next(tracks, app, true, now);
        // One that was paused stays no longer than its player is waited for.
        let over = (self.0.quiet).is_some_and(|since| now.saturating_duration_since(since) >= HOLD);
        (track.filter(|_| !over)).map_or_else(String::new, |track| track.line())
    }
}

/// The players to choose from, by app id and name, with the chosen one.
pub(crate) fn players(chosen: &str) -> Vec<(String, String)> {
    remember_player(chosen);
    player_choices()
}

// --- Which player -----------------------------------------------------------------

/// The players there were since the start and the ones chosen in a source,
/// by app id.
static PLAYERS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn remember_player(app: &str) {
    if app.is_empty() {
        return;
    }
    if let Ok(mut players) = PLAYERS.lock()
        && !players.iter().any(|p| p.eq_ignore_ascii_case(app))
    {
        players.push(app.to_owned());
    }
}

/// What the properties offer: any player, or one of those known.
fn player_choices() -> Vec<(String, String)> {
    let players = PLAYERS.lock().map(|p| p.clone()).unwrap_or_default();
    let mut choices: Vec<(String, String)> = (players.into_iter())
        .map(|app| {
            let name = player_name(&app);
            (app, name)
        })
        .collect();
    choices.sort_by_key(|(_, name)| name.to_lowercase());
    choices.insert(0, (String::new(), tr!("Any player").to_owned()));
    choices
}

/// A player's name from its app id: `Spotify.exe`,
/// `SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify`, `Chrome`.
fn player_name(app: &str) -> String {
    const KNOWN: &[(&str, &str)] = &[
        ("spotify", "Spotify"),
        ("operagx", "Opera GX"),
        ("opera", "Opera"),
        ("msedge", "Microsoft Edge"),
        ("microsoftedge", "Microsoft Edge"),
        ("brave", "Brave"),
        ("vivaldi", "Vivaldi"),
        ("chrome", "Google Chrome"),
        ("firefox", "Firefox"),
        // Firefox goes by a number made from its folder.
        ("308046b0af4a39cb", "Firefox"),
        ("applemusic", "Apple Music"),
        ("itunes", "iTunes"),
        ("zunemusic", "Windows Media Player"),
        ("youtube-music", "YouTube Music"),
        ("youtubemusic", "YouTube Music"),
        ("tidal", "TIDAL"),
        ("deezer", "Deezer"),
        ("amazonmusic", "Amazon Music"),
        ("amazon music", "Amazon Music"),
        ("foobar2000", "foobar2000"),
        ("vlc", "VLC"),
    ];
    let lower = app.to_lowercase();
    if let Some((_, name)) = KNOWN.iter().find(|(part, _)| lower.contains(part)) {
        return (*name).to_owned();
    }
    // The program's name of a path or `package!app`.
    let name = app.rsplit(['\\', '/', '!']).next().unwrap_or(app);
    let end = name.len() - 4 * usize::from(lower.ends_with(".exe"));
    name[..end].to_owned()
}

/// Which player a source shows. It stays with one while that plays, and a
/// moment longer.
#[derive(Default)]
struct Pick {
    held: Option<Track>,
    /// Since when the held player is paused or gone.
    quiet: Option<Instant>,
}

impl Pick {
    /// The song to show out of `tracks`; `app` is the player chosen, empty
    /// for any. With `playing_only` a song that was already paused when its
    /// player got its turn isn't shown.
    fn next(
        &mut self,
        tracks: &[Track],
        app: &str,
        playing_only: bool,
        now: Instant,
    ) -> Option<Track> {
        let fits = |t: &Track| app.is_empty() || t.is_from(app);
        if self.held.as_ref().is_some_and(|held| !fits(held)) {
            *self = Self::default();
        }
        let mut same = None;
        if let Some(held) = &mut self.held {
            same = tracks.iter().find(|t| t.is_from(&held.app));
            if let Some(t) = same {
                *held = t.clone();
            }
            if same.is_some_and(|t| t.playing) {
                self.quiet = None;
                return self.held.clone();
            }
            let quiet = *self.quiet.get_or_insert(now);
            if now.saturating_duration_since(quiet) < HOLD {
                return self.held.clone();
            }
        }
        let mut others = tracks.iter().filter(|t| fits(t));
        let playing = others.clone().find(|t| t.playing);
        let next = playing
            .or(same)
            .or_else(|| others.next().filter(|_| !playing_only));
        if playing.is_some() {
            self.quiet = None;
        }
        self.held = next.cloned();
        self.held.clone()
    }
}

#[cfg(target_os = "macos")]
#[path = "mac/players.rs"]
mod sessions;

#[cfg(windows)]
mod sessions {
    use super::*;
    use std::collections::HashMap;
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSession as Session,
        GlobalSystemMediaTransportControlsSessionManager as Manager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
    };
    use windows::Storage::Streams::DataReader;
    use windows::core::Result;

    /// Covers bigger than this are skipped (a broken player).
    const MAX_COVER: u64 = 16 * 1024 * 1024;
    /// How many polls a song without a cover asks again (players often set
    /// it a moment after the title).
    const COVER_TRIES: u32 = 10;
    /// Covers of players that are gone, kept for when they come back.
    const MAX_COVERS: usize = 16;

    #[derive(Default)]
    struct Cover {
        key: String,
        cover: Option<Arc<Frames>>,
        tries: u32,
    }

    pub(super) fn run(watch: &Watch) {
        let mut manager: Option<Manager> = None;
        let mut warned = false;
        let mut covers = HashMap::new();
        loop {
            if manager.is_none() {
                match Manager::RequestAsync().and_then(|op| op.join()) {
                    Ok(m) => manager = Some(m),
                    Err(e) => {
                        if !warned {
                            log::warn!("now playing: media sessions unavailable: {e}");
                            warned = true;
                        }
                        std::thread::sleep(Duration::from_secs(5));
                        continue;
                    }
                }
            }
            let Some(m) = &manager else { continue };
            let tracks = read_all(m, &mut covers).unwrap_or_else(|e| {
                log::debug!("now playing: {e}");
                Vec::new()
            });
            for track in &tracks {
                remember_player(&track.app);
            }
            watch.set(tracks);
            std::thread::sleep(POLL);
        }
    }

    /// What every player plays, Windows' current one first. A player with
    /// several sessions counts once, with the one that plays.
    fn read_all(manager: &Manager, covers: &mut HashMap<String, Cover>) -> Result<Vec<Track>> {
        let current = manager
            .GetCurrentSession()
            .and_then(|s| s.SourceAppUserModelId())
            .map(|id| id.to_string_lossy())
            .unwrap_or_default();
        let sessions = manager.GetSessions()?;
        let mut tracks: Vec<Track> = Vec::new();
        for i in 0..sessions.Size()? {
            // One that is just going away gives errors; the others count.
            let track = sessions.GetAt(i).and_then(|s| read(&s, covers));
            let Ok(Some(track)) = track else { continue };
            match tracks.iter_mut().find(|t| t.is_from(&track.app)) {
                Some(known) if track.playing && !known.playing => *known = track,
                Some(_) => {}
                None => tracks.push(track),
            }
        }
        tracks.sort_by_key(|t| !t.is_from(&current));
        if covers.len() > MAX_COVERS {
            covers.retain(|app, _| tracks.iter().any(|t| t.app == *app));
        }
        Ok(tracks)
    }

    fn read(s: &Session, covers: &mut HashMap<String, Cover>) -> Result<Option<Track>> {
        let props = s.TryGetMediaPropertiesAsync()?.join()?;
        let title = props.Title()?.to_string_lossy();
        let artist = props.Artist()?.to_string_lossy();
        let album = props
            .AlbumTitle()
            .map(|a| a.to_string_lossy())
            .unwrap_or_default();
        let app = s.SourceAppUserModelId()?.to_string_lossy();
        if title.trim().is_empty() {
            return Ok(None);
        }
        let playing = s
            .GetPlaybackInfo()
            .and_then(|p| p.PlaybackStatus())
            // "Changing" is the moment between two songs.
            .is_ok_and(|st| st == Status::Playing || st == Status::Changing);
        let timeline = s.GetTimelineProperties()?;
        let ticks = |t: i64| Duration::from_nanos(t.max(0) as u64 * 100);
        let start = timeline.StartTime().map_or(0, |t| t.Duration);
        let end = timeline.EndTime().map_or(0, |t| t.Duration);
        let mut position = ticks(timeline.Position().map_or(0, |t| t.Duration) - start);
        let duration = ticks(end - start);
        // The position is as of the player's last report; move it on.
        if playing && let Ok(updated) = timeline.LastUpdatedTime() {
            let since = now_filetime() - updated.UniversalTime;
            // Only believable gaps: some players report a stale time.
            if since > 0 && since < 10 * 60 * 10_000_000 {
                position += ticks(since);
            }
        }
        let key = format!("{app}\n{title}\n{artist}\n{album}");
        let cover = covers.entry(app.clone()).or_default();
        if cover.key != key {
            *cover = Cover {
                key,
                cover: None,
                tries: 0,
            };
        }
        if cover.cover.is_none() && cover.tries < COVER_TRIES {
            cover.tries += 1;
            cover.cover = props
                .Thumbnail()
                .ok()
                .and_then(|t| thumbnail(&t).ok().flatten())
                .and_then(|bytes| decode_image(&bytes).ok())
                .map(Arc::new);
        }
        Ok(Some(Track {
            title,
            artist,
            album,
            app,
            cover: cover.cover.clone(),
            playing,
            position,
            duration,
            at: Instant::now(),
        }))
    }

    fn thumbnail(
        reference: &windows::Storage::Streams::IRandomAccessStreamReference,
    ) -> Result<Option<Vec<u8>>> {
        let stream = reference.OpenReadAsync()?.join()?;
        let size = stream.Size()?;
        if size == 0 || size > MAX_COVER {
            return Ok(None);
        }
        let reader = DataReader::CreateDataReader(&stream)?;
        let loaded = reader.LoadAsync(size as u32)?.join()?;
        let mut bytes = vec![0; loaded as usize];
        reader.ReadBytes(&mut bytes)?;
        Ok(Some(bytes))
    }

    /// Now in Windows' time: 100 ns ticks since 1601.
    fn now_filetime() -> i64 {
        let unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        (unix.as_nanos() / 100) as i64 + 116_444_736_000_000_000
    }
}

// --- The source type ---------------------------------------------------------------

pub(crate) fn source_type() -> FrameSourceType {
    FrameSourceType {
        id: NOW_PLAYING_SOURCE,
        name: tr!("Now Playing"),
        settings: vec![
            Setting::Live {
                name: "player",
                label: tr!("Show music from"),
                choices: LiveChoices(player_choices),
            },
            Setting::Int {
                name: "width",
                label: tr!("Width"),
                min: 200,
                max: 1920,
                step: 10,
                suffix: " px",
                default: 560,
            },
            Setting::Int {
                name: "height",
                label: tr!("Height"),
                min: 60,
                max: 540,
                step: 2,
                suffix: " px",
                default: 160,
            },
            Setting::Int {
                name: "radius",
                label: tr!("Corner radius"),
                min: 0,
                max: 80,
                step: 1,
                suffix: " px",
                default: 18,
            },
            Setting::Color {
                name: "accent",
                label: tr!("Accent colour"),
                // 0xAABBGGRR: #FF3B4A.
                default: 0xFF4A_3BFF,
            },
            Setting::Color {
                name: "background",
                label: tr!("Background"),
                // #120B0E at 92 %.
                default: 0xEB0E_0B12,
            },
            Setting::Color {
                name: "text_color",
                label: tr!("Text colour"),
                default: 0xFFFF_FFFF,
            },
            Setting::Bool {
                name: "glow",
                label: tr!("Glow"),
                default: true,
            },
            Setting::Bool {
                name: "bars",
                label: tr!("Moving bars"),
                default: true,
            },
            Setting::Bool {
                name: "progress",
                label: tr!("Time and progress"),
                default: true,
            },
            Setting::Bool {
                name: "hide_idle",
                label: tr!("Hide when nothing plays"),
                default: true,
            },
        ],
        hides: None,
        gpu: false,
        linear: false,
        create: Arc::new(|sink| -> Box<dyn FrameSource> {
            let (style, rx) = mpsc::channel();
            let watch = watch().clone();
            let _ = std::thread::Builder::new()
                .name("Now Playing source".into())
                .spawn(move || draw_loop(&watch, &rx, &sink));
            Box::new(NowPlayingSource { style })
        }),
    }
}

/// How a Now Playing source looks; from its settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Style {
    pub width: u32,
    pub height: u32,
    pub radius: f32,
    /// 0xAABBGGRR, like OBS.
    pub accent: u32,
    pub background: u32,
    pub text: u32,
    pub glow: bool,
    pub bars: bool,
    pub progress: bool,
    pub hide_idle: bool,
}

impl Style {
    fn from_settings(s: &SettingsView<'_>) -> Self {
        let int = |name: &str, min: i64, max: i64| s.int(name).clamp(min, max);
        Self {
            width: int("width", 200, 1920) as u32,
            height: int("height", 60, 540) as u32,
            radius: int("radius", 0, 80) as f32,
            accent: s.int("accent") as u32,
            background: s.int("background") as u32,
            text: s.int("text_color") as u32,
            glow: s.bool("glow"),
            bars: s.bool("bars"),
            progress: s.bool("progress"),
            hide_idle: s.bool("hide_idle"),
        }
    }
}

/// A source's settings: the look, and the player's app id (empty for any).
type Wanted = (Style, String);

struct NowPlayingSource {
    style: Sender<Wanted>,
}

impl FrameSource for NowPlayingSource {
    fn update(&mut self, settings: &SettingsView<'_>) {
        // So the properties name it also while it isn't running.
        let player = settings.string("player");
        remember_player(&player);
        let _ = self.style.send((Style::from_settings(settings), player));
    }
}

fn draw_loop(watch: &Watch, styles: &Receiver<Wanted>, sink: &FrameSink) {
    let Ok(mut wanted) = styles.recv() else {
        return;
    };
    let mut pick = Pick::default();
    let mut card = Card::default();
    let mut last: Option<Vec<u8>> = None;
    loop {
        loop {
            match styles.try_recv() {
                Ok(new) => wanted = new,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let (version, tracks) = watch.get();
        let now = Instant::now();
        let (style, player) = &wanted;
        let track = pick.next(&tracks, player, style.hide_idle, now);
        let (frame, moving) = card.draw(style, track.as_ref(), now, crate::levels::desktop_db());
        if last.as_ref() != Some(&frame.rgba) {
            last = Some(frame.rgba.clone());
            sink.show(frame);
        }
        if moving {
            match styles.recv_timeout(TICK) {
                Ok(new) => wanted = new,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            watch.wait(version, IDLE);
        }
    }
}

// --- Drawing -----------------------------------------------------------------------

/// A source's drawing state.
#[derive(Default)]
pub(crate) struct Card {
    glyphs: Glyphs,
    /// How visible the card is, 0–1, and when that was.
    shown: f32,
    last: Option<Instant>,
    /// When the song stopped playing.
    paused_since: Option<Instant>,
    /// The bars' level, smoothed (0–1).
    level: f32,
    /// The last song, kept while the card fades out.
    kept: Option<Track>,
    /// Since when that is the song.
    kept_since: Option<Instant>,
    started: Option<Instant>,
    /// The drawn [`Base`] for a style and cover (by address).
    base: Option<((Style, usize), Canvas)>,
}

/// The card's parts that don't move: glow, background, rim and cover.
struct Base {
    card: (f32, f32, f32, f32),
    radius: f32,
    margin: f32,
    cover: (f32, f32, f32, f32),
    cover_r: f32,
}

impl Base {
    fn paint(
        &self,
        canvas: &mut Canvas,
        style: &Style,
        frames: Option<&Arc<Frames>>,
        t: f32,
        alpha: f32,
    ) {
        let accent = rgba(style.accent);
        let accent3 = [accent[0], accent[1], accent[2]];
        let bg = rgba(style.background);
        let (card, radius) = (self.card, self.radius);
        if style.glow {
            canvas.glow(card, radius, self.margin, accent3, 0.75 * alpha);
        }
        canvas.rounded(
            card,
            radius,
            [bg[0], bg[1], bg[2]],
            f32::from(bg[3]) / 255.0 * alpha,
        );
        if style.glow {
            // A thin accent rim.
            let rim = (card.3 * 0.012).max(1.0);
            ring(canvas, card, radius, rim, accent3, 0.55 * alpha);
        }
        match frames {
            Some(frames) => {
                let ms = (t * 1000.0) as u64;
                canvas.picture_rounded(
                    frames.frame_at(ms),
                    (frames.width, frames.height),
                    self.cover,
                    self.cover_r,
                    alpha,
                );
            }
            None => {
                canvas.rounded(self.cover, self.cover_r, accent3, 0.25 * alpha);
                note(canvas, self.cover, accent3, 0.9 * alpha);
            }
        }
    }
}

/// `0:17`, `2:29`, `1:02:03`.
pub(crate) fn clock(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

/// A number from 0 to 1 for bar `i`, the same every time.
fn hash(i: u32, salt: u32) -> f32 {
    let mut x = i.wrapping_mul(0x9E37_79B9) ^ salt.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x & 0xFFFF) as f32 / 65535.0
}

impl Card {
    /// Draws the card for `track`. Returns the picture and whether it moves.
    pub(crate) fn draw(
        &mut self,
        style: &Style,
        track: Option<&Track>,
        now: Instant,
        level_db: Option<f32>,
    ) -> (Frame, bool) {
        let started = *self.started.get_or_insert(now);
        let dt = self
            .last
            .map_or(0.0, |l| now.saturating_duration_since(l).as_secs_f32())
            .min(0.5);
        self.last = Some(now);
        let playing = track.is_some_and(|t| t.playing);
        if playing {
            self.paused_since = None;
        } else if self.paused_since.is_none() {
            self.paused_since = Some(now);
        }
        if let Some(t) = track {
            let mut t = t.clone();
            let before = self.kept.take();
            if !before.as_ref().is_some_and(|b| b.same_song(&t)) {
                self.kept_since = Some(now);
            }
            // Players often give the cover a moment after the title.
            let fresh =
                (self.kept_since).is_some_and(|s| now.saturating_duration_since(s) < COVER_WAIT);
            if t.cover.is_none() && fresh {
                t.cover = before.filter(|b| b.app == t.app).and_then(|b| b.cover);
            }
            self.kept = Some(t);
        } else if !style.hide_idle {
            // The card says that nothing plays; one that hides fades out with
            // the last song.
            self.kept = None;
        }
        let idle_for = self
            .paused_since
            .map_or(0.0, |p| now.saturating_duration_since(p).as_secs_f32());
        let want = if !style.hide_idle || playing || (track.is_some() && idle_for < LINGER) {
            1.0
        } else {
            0.0
        };
        let step = if dt == 0.0 { 1.0 } else { dt / FADE };
        self.shown = if want > self.shown {
            (self.shown + step).min(want)
        } else {
            // Not below `want`: fully shown it stays so, else every other
            // frame would be dimmer.
            (self.shown - step).max(want)
        };
        let fading = self.shown != want;

        // The bars follow Desktop Audio; without it they just dance.
        let target = if playing {
            level_db.map_or(0.6, |db| ((db + 50.0) / 45.0).clamp(0.0, 1.0))
        } else {
            0.0
        };
        // Slow enough that a beat swells instead of flashing.
        let rate = if target > self.level { 5.0 } else { 1.5 };
        self.level += (target - self.level) * (rate * dt).min(1.0);
        let bars_moving = style.bars && (playing || self.level > 0.01);

        let (w, h) = (style.width, style.height);
        let mut canvas = Canvas::new(w, h, [0, 0, 0, 0]);
        let alpha = self.shown;
        if alpha <= 0.0 {
            return (canvas.into_frame(), fading);
        }
        let kept = self.kept.clone();
        let track = kept.as_ref();
        let t = now.saturating_duration_since(started).as_secs_f32();
        let scrolling = self.paint(&mut canvas, style, track, now, t, alpha);
        let moving = fading || bars_moving || (playing && style.progress) || scrolling;
        (canvas.into_frame(), moving)
    }

    fn paint(
        &mut self,
        canvas: &mut Canvas,
        style: &Style,
        track: Option<&Track>,
        now: Instant,
        t: f32,
        alpha: f32,
    ) -> bool {
        let (w, h) = (style.width as f32, style.height as f32);
        let accent = rgba(style.accent);
        let accent3 = [accent[0], accent[1], accent[2]];
        let text = rgba(style.text);
        let text3 = [text[0], text[1], text[2]];
        let text_a = f32::from(text[3]) / 255.0 * alpha;

        // The glow needs room around the card.
        let margin = if style.glow { (h * 0.14).round() } else { 0.0 };
        let card = (margin, margin, w - 2.0 * margin, h - 2.0 * margin);
        let (cx, cy, cw, ch) = card;
        if cw < 20.0 || ch < 20.0 {
            return false;
        }
        let radius = style.radius.min(ch / 2.0);
        let pad = (ch * 0.13).round();
        let side = ch - 2.0 * pad;
        let cover = (cx + pad, cy + pad, side, side);
        let cover_r = (radius * 0.6).min(side * 0.2);
        let frames = track.and_then(|t| t.cover.as_ref());
        let base = Base {
            card,
            radius,
            margin,
            cover,
            cover_r,
        };
        // The glow and the card cost most; while fully shown with a still
        // cover they are drawn once and copied (QA: the CPU at 30 frames/s).
        if alpha >= 1.0 && frames.is_none_or(|f| f.frames.len() <= 1) {
            let key = (*style, frames.map_or(0, |f| Arc::as_ptr(f) as usize));
            if self.base.as_ref().is_none_or(|(k, _)| *k != key) {
                let mut layer = Canvas::new(canvas.width, canvas.height, [0, 0, 0, 0]);
                base.paint(&mut layer, style, frames, t, 1.0);
                self.base = Some((key, layer));
            }
            if let Some((_, layer)) = &self.base {
                canvas.clone_from(layer);
            }
        } else {
            base.paint(canvas, style, frames, t, alpha);
        }

        let left = cx + pad + side + pad * 0.9;
        let right = cx + cw - pad;
        let avail = right - left;
        if avail < 20.0 {
            return false;
        }
        let title_px = (ch * 0.19).round();
        let artist_px = (ch * 0.14).round();
        let small_px = (ch * 0.115).round();
        let (title, artist) = match track {
            Some(t) => (t.title.as_str(), t.artist.as_str()),
            None => (tr!("Nothing playing"), ""),
        };
        let title_h = title_px * 1.3;
        let mut top = cy + pad - title_px * 0.1;
        let scrolling = self.marquee(
            canvas,
            title,
            Ink {
                bold: true,
                px: title_px,
                color: text3,
                alpha: text_a,
                shadow: false,
            },
            (left, top, title_h),
            avail,
            t,
        );
        top += title_h;
        if !artist.is_empty() {
            let line = self.glyphs.fit(artist, false, artist_px, avail);
            self.glyphs.draw(
                canvas,
                &line,
                Ink {
                    bold: false,
                    px: artist_px,
                    color: text3,
                    alpha: text_a * 0.7,
                    shadow: false,
                },
                (left, top, artist_px * 1.3),
                (left, right),
            );
        }

        let Some(track) = track else {
            return scrolling;
        };
        let progress_h = (ch * 0.035).max(2.0).round();
        let bottom = cy + ch - pad;
        let duration = track.duration;
        let position = track.position_at(now);
        let shown_progress = style.progress && !duration.is_zero();
        let done = if shown_progress {
            (position.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let row_h = small_px * 1.4;
        let row_top = if shown_progress {
            bottom - progress_h - row_h * 1.05
        } else {
            bottom - row_h
        };
        let (mut bars_left, mut bars_right) = (left, right);
        if shown_progress {
            let ink = Ink {
                bold: false,
                px: small_px,
                color: text3,
                alpha: text_a * 0.8,
                shadow: false,
            };
            let now_text = clock(position);
            let end_text = clock(duration);
            let now_w = self.glyphs.text_width(&now_text, false, small_px);
            let end_w = self.glyphs.text_width(&end_text, false, small_px);
            self.glyphs.draw(
                canvas,
                &now_text,
                ink,
                (left, row_top, row_h),
                (left, right),
            );
            self.glyphs.draw(
                canvas,
                &end_text,
                ink,
                (right - end_w, row_top, row_h),
                (left, right),
            );
            bars_left = left + now_w + small_px * 0.8;
            bars_right = right - end_w - small_px * 0.8;

            // The progress bar.
            let bar = (left, bottom - progress_h, avail, progress_h);
            canvas.rounded(bar, progress_h / 2.0, text3, 0.18 * alpha);
            if done > 0.0 {
                let fill = (
                    left,
                    bottom - progress_h,
                    (avail * done).max(progress_h),
                    progress_h,
                );
                canvas.rounded(fill, progress_h / 2.0, accent3, alpha);
            }
        }
        if style.bars && bars_right - bars_left > 10.0 {
            self.bars(
                canvas,
                (bars_left, row_top, bars_right - bars_left, row_h),
                done,
                accent3,
                alpha,
                t,
                track.playing,
            );
        }
        scrolling
    }

    /// `text` in one line `width` wide; scrolls slowly when it is longer.
    /// Whether it does.
    fn marquee(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        ink: Ink,
        (x, top, line_h): (f32, f32, f32),
        width: f32,
        t: f32,
    ) -> bool {
        let full = self.glyphs.text_width(text, ink.bold, ink.px);
        let clip = (x, x + width);
        if full <= width {
            self.glyphs.draw(canvas, text, ink, (x, top, line_h), clip);
            return false;
        }
        // Pause at the start, then scroll by one copy and a gap.
        let gap = ink.px * 2.5;
        let speed = ink.px * 1.6;
        let span = full + gap;
        let cycle = span / speed + 2.0;
        let phase = t % cycle;
        let shift = if phase < 2.0 {
            0.0
        } else {
            (phase - 2.0) * speed
        };
        self.glyphs
            .draw(canvas, text, ink, (x - shift, top, line_h), clip);
        self.glyphs
            .draw(canvas, text, ink, (x - shift + span, top, line_h), clip);
        true
    }

    /// Bars like a sound wave; those before `done` are bright.
    #[allow(clippy::too_many_arguments)]
    fn bars(
        &self,
        canvas: &mut Canvas,
        (x, y, w, h): (f32, f32, f32, f32),
        done: f32,
        color: [u8; 3],
        alpha: f32,
        t: f32,
        playing: bool,
    ) {
        let bar_w = (h * 0.16).clamp(2.0, 8.0).round();
        let gap = (bar_w * 0.7).max(1.0).round();
        let count = ((w + gap) / (bar_w + gap)).floor() as u32;
        if count == 0 {
            return;
        }
        let used = count as f32 * (bar_w + gap) - gap;
        let start = x + (w - used) / 2.0;
        let min = bar_w;
        for i in 0..count {
            // A fixed outline per bar, made to move by the level.
            let shape = 0.35 + 0.65 * hash(i, 7);
            let speed = 2.0 + 5.0 * hash(i, 13);
            let wobble = 0.5 + 0.5 * (t * speed + hash(i, 29) * std::f32::consts::TAU).sin();
            let lively = if playing { 0.25 + 0.75 * wobble } else { 1.0 };
            let level = self.level.max(0.08);
            let bh = (min + (h - min) * shape * lively * level).min(h);
            let bx = start + i as f32 * (bar_w + gap);
            let by = y + (h - bh) / 2.0;
            let past = (i as f32 + 0.5) / count as f32 <= done;
            let a = if past { 1.0 } else { 0.4 };
            canvas.rounded((bx, by, bar_w, bh), bar_w / 2.0, color, a * alpha);
        }
    }
}

/// An outline `width` thick just inside the rounded rectangle `rect`.
fn ring(
    canvas: &mut Canvas,
    rect: (f32, f32, f32, f32),
    r: f32,
    width: f32,
    color: [u8; 3],
    alpha: f32,
) {
    let (x, y, w, h) = rect;
    let colorf = color.map(f32::from);
    for py in (y.floor() as i32).max(0)..((y + h).ceil() as i32).min(canvas.height as i32) {
        for px in (x.floor() as i32).max(0)..((x + w).ceil() as i32).min(canvas.width as i32) {
            let d = crate::draw::rounded_distance((px as f32 + 0.5, py as f32 + 0.5), rect, r);
            // Inside the edge, `width` deep.
            let a = (0.5 - d).clamp(0.0, 1.0) * (0.5 + d + width).clamp(0.0, 1.0);
            if a > 0.0 {
                canvas.blend(px, py, colorf, a * alpha);
            }
        }
    }
}

/// A simple music note in the middle of `rect`, for songs without a cover.
fn note(canvas: &mut Canvas, (x, y, w, h): (f32, f32, f32, f32), color: [u8; 3], alpha: f32) {
    let s = w.min(h);
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let head = s * 0.13;
    let stem_w = (s * 0.05).max(1.5);
    let head_rect = (
        cx - s * 0.16 - head,
        cy + s * 0.12 - head * 0.8,
        head * 2.0,
        head * 1.6,
    );
    canvas.rounded(head_rect, head, color, alpha);
    let stem_x = cx - s * 0.16 + head - stem_w;
    canvas.rounded(
        (stem_x, cy - s * 0.25, stem_w, s * 0.38),
        stem_w / 2.0,
        color,
        alpha,
    );
    canvas.rounded(
        (stem_x, cy - s * 0.25, s * 0.22, stem_w * 1.6),
        stem_w / 2.0,
        color,
        alpha,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> Style {
        Style {
            width: 560,
            height: 160,
            radius: 18.0,
            accent: 0xFF4A_3BFF,
            background: 0xEB0E_0B12,
            text: 0xFFFF_FFFF,
            glow: true,
            bars: true,
            progress: true,
            hide_idle: true,
        }
    }

    fn track(playing: bool) -> Track {
        Track {
            title: "Falling In Love".into(),
            artist: "Sweezy".into(),
            album: String::new(),
            app: "Spotify.exe".into(),
            cover: Some(Arc::new(Frames {
                width: 2,
                height: 2,
                frames: vec![[0, 255, 0, 255].repeat(4)],
                delays_ms: vec![0],
            })),
            playing,
            position: Duration::from_secs(17),
            duration: Duration::from_secs(149),
            at: Instant::now(),
        }
    }

    #[test]
    fn a_line_for_the_overlay() {
        let start = Instant::now();
        let mut listener = Listener::default();
        let mut line = |tracks: &[Track], app: &str, secs| {
            listener.line_of(tracks, app, start + Duration::from_secs(secs))
        };
        let song = "Sweezy – Falling In Love";
        assert_eq!(line(&[], "", 0), "");
        assert_eq!(line(&[track(false)], "", 1), "", "paused already");
        assert_eq!(line(&[track(true)], "", 2), song);
        // Paused, it stays for a moment.
        assert_eq!(line(&[track(false)], "", 10), song);
        assert_eq!(line(&[track(false)], "", 12), song);
        assert_eq!(line(&[track(false)], "", 14), "");
        assert_eq!(line(&[track(true)], "", 15), song);
        // Only the chosen player counts.
        assert_eq!(line(&[track(true)], "Opera", 16), "");
        let video = Track {
            artist: String::new(),
            ..from("Opera", true)
        };
        assert_eq!(line(&[track(true), video], "opera", 17), "Falling In Love");
    }

    #[test]
    fn clock_reads_like_a_player() {
        assert_eq!(clock(Duration::from_secs(17)), "00:17");
        assert_eq!(clock(Duration::from_secs(149)), "02:29");
        assert_eq!(clock(Duration::from_secs(3723)), "1:02:03");
    }

    #[test]
    fn position_moves_only_while_playing() {
        let t = track(true);
        let later = t.at + Duration::from_secs(3);
        assert_eq!(t.position_at(later), Duration::from_secs(20));
        let much_later = t.at + Duration::from_secs(1000);
        assert_eq!(t.position_at(much_later), t.duration);
        let paused = track(false);
        assert_eq!(paused.position_at(later), Duration::from_secs(17));
    }

    fn from(app: &str, playing: bool) -> Track {
        Track {
            app: app.into(),
            ..track(playing)
        }
    }

    #[test]
    fn a_player_that_comes_and_goes_keeps_the_card() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let (spotify, browser) = (from("Spotify.exe", false), from("Opera", true));
        let both = [spotify.clone(), browser];
        let mut pick = Pick::default();
        let mut shown =
            |tracks: &[Track], ms: u64| (pick.next(tracks, "", true, at(ms))).map(|t| t.app);
        let opera = Some("Opera".to_owned());
        assert_eq!(shown(&both, 0), opera);
        // As Opera did on 2026-12-24: gone for 1.3 s, back, gone again.
        assert_eq!(shown(&both[..1], 500), opera);
        assert_eq!(shown(&both[..1], 1300), opera);
        assert_eq!(shown(&both, 1800), opera);
        assert_eq!(shown(&both[..1], 3000), opera);
        assert_eq!(shown(&[], 5900), opera);
        // For good: the paused song isn't dug out for that.
        assert_eq!(shown(&both[..1], 6100), None);
        // Not even one that plays takes over from one that still does.
        let playing = [from("Spotify.exe", true), from("Opera", true)];
        assert_eq!(shown(&playing[1..], 7000), opera);
        assert_eq!(shown(&playing, 8000), opera);
        // Only once that has been paused for a while.
        let paused = [from("Spotify.exe", true), from("Opera", false)];
        assert_eq!(shown(&paused, 9000), opera);
        assert_eq!(shown(&paused, 12_100), Some("Spotify.exe".to_owned()));
    }

    #[test]
    fn a_chosen_player_is_the_only_one() {
        let start = Instant::now();
        let tracks = [from("Opera", true), from("Spotify.exe", true)];
        let mut pick = Pick::default();
        let mut shown =
            |tracks: &[Track], app: &str| (pick.next(tracks, app, false, start)).map(|t| t.app);
        assert_eq!(shown(&tracks, ""), Some("Opera".to_owned()));
        assert_eq!(
            shown(&tracks, "spotify.exe"),
            Some("Spotify.exe".to_owned())
        );
        assert_eq!(shown(&tracks[..1], "chrome"), None);
        // Chosen while it doesn't run, it shows once it does.
        assert_eq!(shown(&tracks[..1], "Spotify.exe"), None);
        assert_eq!(
            shown(&tracks, "Spotify.exe"),
            Some("Spotify.exe".to_owned())
        );
    }

    #[test]
    fn players_have_readable_names() {
        for (app, name) in [
            ("Spotify.exe", "Spotify"),
            ("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify", "Spotify"),
            ("OperaSoftware.OperaGXWebBrowser.1708020167", "Opera GX"),
            ("Chrome", "Google Chrome"),
            ("308046B0AF4A39CB", "Firefox"),
            ("C:\\Tools\\Player.EXE", "Player"),
            ("Some.Package_abc!App", "App"),
            ("Musikspieler", "Musikspieler"),
        ] {
            assert_eq!(player_name(app), name);
        }
    }

    #[test]
    fn choices_name_the_chosen_player() {
        remember_player("Spotify.exe");
        remember_player("SPOTIFY.EXE");
        remember_player("");
        let choices = player_choices();
        assert_eq!(choices[0].0, "");
        let spotify = choices.iter().filter(|(_, name)| name == "Spotify");
        assert_eq!(spotify.count(), 1);
    }

    #[test]
    fn a_shown_card_does_not_flicker() {
        let mut still = style();
        still.bars = false;
        still.progress = false;
        let mut card = Card::default();
        let start = Instant::now();
        let (first, _) = card.draw(&still, Some(&track(true)), start, None);
        for i in 1..30u32 {
            let now = start + TICK * i;
            let (frame, moving) = card.draw(&still, Some(&track(true)), now, None);
            assert!(frame.rgba == first.rgba, "frame {i} looks different");
            assert!(!moving, "nothing moves in frame {i}");
        }
    }

    #[test]
    fn the_bars_swell_with_a_beat() {
        let mut card = Card::default();
        let start = Instant::now();
        let mut before = 0.0;
        for i in 0..90u32 {
            // Loud and silent in turn, faster than any beat.
            let db = if i / 3 % 2 == 0 {
                -8.0
            } else {
                f32::NEG_INFINITY
            };
            let now = start + TICK * i;
            card.draw(&style(), Some(&track(true)), now, Some(db));
            let change = (card.level - before).abs();
            assert!(change < 0.18, "jumps by {change} at {i}");
            before = card.level;
        }
        assert!(before > 0.3, "{before}");
    }

    #[test]
    fn the_old_cover_stays_until_the_new_one_is_there() {
        let mut card = Card::default();
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let old = track(true);
        card.draw(&style(), Some(&old), start, None);
        let new = Track {
            title: "Next".into(),
            cover: None,
            ..track(true)
        };
        for (ms, kept) in [(500, true), (1500, true), (2600, false)] {
            card.draw(&style(), Some(&new), at(ms), None);
            let shown = card.kept.as_ref().unwrap();
            assert_eq!(shown.title, "Next");
            assert_eq!(shown.cover.is_some(), kept, "after {ms} ms");
        }
    }

    #[test]
    fn a_card_that_never_hides_forgets_the_last_song() {
        let mut always = style();
        always.hide_idle = false;
        let start = Instant::now();
        let later = start + Duration::from_secs(10);
        let mut used = Card::default();
        used.draw(&always, Some(&track(true)), start, None);
        used.level = 0.0;
        let (after, _) = used.draw(&always, None, later, None);
        let mut fresh = Card {
            started: used.started,
            ..Card::default()
        };
        let (fresh, _) = fresh.draw(&always, None, later, None);
        let differ = after.rgba.iter().zip(&fresh.rgba).enumerate();
        let differ: Vec<_> = differ.filter(|(_, (a, b))| a != b).take(8).collect();
        assert!(differ.is_empty(), "{differ:?}");
        assert!(used.kept.is_none(), "the song is let go");
    }

    #[test]
    fn draws_cover_and_card() {
        let mut card = Card::default();
        let now = Instant::now();
        let (frame, moving) = card.draw(&style(), Some(&track(true)), now, Some(-10.0));
        assert!(moving);
        assert_eq!(frame.rgba.len(), 560 * 160 * 4);
        let px = |x: u32, y: u32| {
            let i = ((y * 560 + x) * 4) as usize;
            [
                frame.rgba[i],
                frame.rgba[i + 1],
                frame.rgba[i + 2],
                frame.rgba[i + 3],
            ]
        };
        // The cover is green, left in the card.
        let margin = (160.0f32 * 0.14).round() as u32;
        let ch = 160 - 2 * margin;
        let pad = (ch as f32 * 0.13).round() as u32;
        let c = px(margin + pad + ch / 4, 80);
        assert!(c[1] > 200 && c[0] < 60, "cover pixel {c:?}");
        // The glow shows outside the card, the corners stay clear.
        assert!(px(margin - 3, 80)[3] > 0);
        assert_eq!(px(0, 0)[3], 0);
    }

    #[test]
    fn hides_when_nothing_plays() {
        let mut card = Card::default();
        let start = Instant::now();
        let (frame, _) = card.draw(&style(), None, start, None);
        assert!(
            frame.rgba.chunks(4).all(|p| p[3] == 0),
            "hidden from the start"
        );
        let mut shown = style();
        shown.hide_idle = false;
        let mut card = Card::default();
        let (frame, _) = card.draw(&shown, None, start, None);
        assert!(
            frame.rgba.chunks(4).any(|p| p[3] > 0),
            "kept without a song"
        );
    }

    #[test]
    fn paused_songs_linger_then_fade() {
        let mut card = Card::default();
        let start = Instant::now();
        let paused = track(false);
        let (frame, _) = card.draw(&style(), Some(&paused), start, None);
        assert!(frame.rgba.chunks(4).any(|p| p[3] > 0));
        let mut t = start;
        for _ in 0..40 {
            t += Duration::from_millis(200);
            card.draw(&style(), Some(&paused), t, None);
        }
        let (frame, moving) = card.draw(&style(), Some(&paused), t, None);
        assert!(frame.rgba.chunks(4).all(|p| p[3] == 0));
        assert!(!moving);
    }
}
