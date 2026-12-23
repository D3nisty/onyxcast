//! The thread that listens: sound comes in from libobs' audio thread,
//! words go out to the [`CaptionFeed`].
//!
//! While nobody speaks the recogniser isn't run at all: a gate watches the
//! level, and each stretch of speech is recognised from a fresh start.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use onyxcast_obs::{Endpoint, Recognizer, SoundPiece, SoundQueue, SpeechToken};

use super::hidden::HiddenWords;
use super::{Caption, CaptionFeed, CaptionLanguage, CaptionWord, SpeechFinder};

/// A pause this long ends a caption. After more than some minutes without
/// one it is cut anyway.
const ENDPOINT: Endpoint = Endpoint {
    pause: 0.8,
    longest: 300.0,
};

/// Louder than this always counts as speech; quieter sound does when it
/// stands out from the room's noise by [`MARGIN_DB`]. Taking noise for
/// speech only costs some processor time, the other way words are lost.
const ALWAYS_DB: f32 = -40.0;
const NEVER_DB: f32 = -65.0;
const MARGIN_DB: f32 = 6.0;
/// The room's noise is the quietest moment of this long.
const FLOOR_S: f32 = 8.0;
/// How long after the last loud moment it goes on listening, how much
/// before the first one it hears too, and the silence the recogniser
/// needs to let go of the last word.
const HOLD_S: f32 = 1.0;
const BEFORE_S: f32 = 0.4;
const FLUSH_S: f32 = 0.9;
/// Sound that starts this far from where the last ended isn't its
/// continuation.
const GAP_NS: u64 = 300_000_000;
/// How long the last part of a word is taken to last.
const TAIL_NS: u64 = 300_000_000;

/// How the thread is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Progress {
    Loading,
    Listening,
    Failed(String),
}

pub(crate) struct Listener {
    pub(crate) queue: Arc<SoundQueue>,
    progress: Arc<Mutex<Progress>>,
    thread: Option<JoinHandle<()>>,
}

impl Listener {
    /// Starts loading the model for `language` and then listening to what
    /// comes into [`Self::queue`]. `wake` is called when there are new
    /// words or [`Self::progress`] changed.
    pub(crate) fn start(
        find: SpeechFinder,
        language: CaptionLanguage,
        hidden: &[String],
        rate: u32,
        feed: Arc<CaptionFeed>,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let queue = Arc::new(SoundQueue::default());
        let progress = Arc::new(Mutex::new(Progress::Loading));
        let hidden = HiddenWords::new(hidden);
        // Taken here: the feed may be cleared before the model is loaded.
        let round = feed.round();
        let thread = std::thread::Builder::new().name("Captions".into()).spawn({
            let (queue, progress) = (queue.clone(), progress.clone());
            move || {
                let tell = |now: Progress| {
                    if let Ok(mut progress) = progress.lock() {
                        *progress = now;
                    }
                    wake();
                };
                // At normal priority: it is one thread and mostly idle, and
                // below it, a busy PC took over a minute to load the model.
                let started = Instant::now();
                let opened = (find.0)(language)
                    .and_then(|files| Recognizer::open(&files, ENDPOINT).map_err(|e| describe(&e)));
                let recognizer = match opened {
                    Ok(recognizer) => recognizer,
                    Err(why) => {
                        log::warn!("captions: {why}");
                        return tell(Progress::Failed(why));
                    }
                };
                log::info!(
                    "captions: the {language:?} model loaded in {} ms",
                    started.elapsed().as_millis()
                );
                tell(Progress::Listening);
                let mut hearing = Hearing::new(recognizer, rate, hidden, feed, round);
                // What was said while loading is too old to show.
                let _ = queue.take(rate, Duration::ZERO);
                while let Some(pieces) = queue.take(rate, Duration::from_secs(1)) {
                    if hearing.hear(&pieces, Instant::now()) {
                        wake();
                    }
                }
                // The end of a recording may still want the last word.
                hearing.finish(Instant::now());
            }
        });
        if let Err(err) = &thread
            && let Ok(mut progress) = progress.lock()
        {
            *progress = Progress::Failed(err.to_string());
        }
        Self {
            queue,
            progress,
            thread: thread.ok(),
        }
    }

    pub(crate) fn progress(&self) -> Progress {
        self.progress
            .lock()
            .map_or(Progress::Loading, |p| p.clone())
    }

    /// Waits for the thread; only at the end of the program, where loading
    /// a model could hold it up for some seconds.
    pub(crate) fn join(mut self) {
        self.queue.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Listener {
    /// The thread ends by itself, after loading at the latest.
    fn drop(&mut self) {
        self.queue.close();
    }
}

/// Why the recogniser didn't start, for the user; the details are logged.
fn describe(error: &onyxcast_obs::SpeechError) -> String {
    use onyxcast_obs::SpeechError as E;
    log::warn!("captions: {error}");
    match error {
        E::OtherRuntime(_) => tr!(
            "A plugin uses another version of the speech library's onnxruntime.dll; remove the plugin to use captions"
        )
        .into(),
        E::Library(_) | E::Version(_) => tr!("The speech recognition could not be loaded").into(),
        E::Model => tr!("The speech model could not be loaded; delete it and download it again").into(),
    }
}

/// What [`Hearing`] needs of a recogniser.
pub(super) trait Recognize {
    fn accept(&mut self, rate: u32, samples: &[f32]);
    fn decode(&mut self) -> bool;
    fn tokens(&self) -> Vec<SpeechToken>;
    fn is_endpoint(&self) -> bool;
    fn reset(&mut self);
    fn restart(&mut self);
}

impl Recognize for Recognizer {
    fn accept(&mut self, rate: u32, samples: &[f32]) {
        Recognizer::accept(self, rate, samples);
    }
    fn decode(&mut self) -> bool {
        Recognizer::decode(self)
    }
    fn tokens(&self) -> Vec<SpeechToken> {
        Recognizer::tokens(self)
    }
    fn is_endpoint(&self) -> bool {
        Recognizer::is_endpoint(self)
    }
    fn reset(&mut self) {
        Recognizer::reset(self);
    }
    fn restart(&mut self) {
        Recognizer::restart(self);
    }
}

/// Turns sound into captions.
pub(super) struct Hearing<R> {
    recognizer: R,
    rate: u32,
    hidden: HiddenWords,
    feed: Arc<CaptionFeed>,
    /// The feed's round this listener belongs to.
    round: u64,
    gate: Gate,
    /// The last moments before the gate opens.
    before: VecDeque<SoundPiece>,
    /// Since when the recogniser listens (ns); `None` while it is quiet.
    since: Option<u64>,
    /// Where the last piece ended (ns).
    end: u64,
    /// The caption being made.
    caption: Caption,
}

impl<R: Recognize> Hearing<R> {
    fn new(
        recognizer: R,
        rate: u32,
        hidden: HiddenWords,
        feed: Arc<CaptionFeed>,
        round: u64,
    ) -> Self {
        let caption = Caption {
            id: feed.next_id(),
            words: Vec::new(),
            done: false,
        };
        Self {
            recognizer,
            rate,
            hidden,
            feed,
            round,
            gate: Gate::default(),
            before: VecDeque::new(),
            since: None,
            end: 0,
            caption,
        }
    }

    /// Takes the next sound. Returns whether the captions changed.
    fn hear(&mut self, pieces: &[SoundPiece], now: Instant) -> bool {
        let mut changed = false;
        for piece in pieces {
            if piece.at.abs_diff(self.end) > GAP_NS {
                changed |= self.finish(now);
                self.before.clear();
            }
            self.end = piece.at + self.ns(piece.samples.len());
            let open = self.gate.pass(&piece.samples, self.rate);
            match (open, self.since) {
                (true, Some(_)) => self.recognizer.accept(self.rate, &piece.samples),
                (true, None) => {
                    self.recognizer.restart();
                    self.since = Some(self.before.front().map_or(piece.at, |p| p.at));
                    for early in self.before.drain(..) {
                        self.recognizer.accept(self.rate, &early.samples);
                    }
                    self.recognizer.accept(self.rate, &piece.samples);
                }
                (false, Some(_)) => changed |= self.finish(now),
                (false, None) => {
                    self.before.push_back(piece.clone());
                    let keep = (BEFORE_S * self.rate as f32) as usize;
                    let mut held: usize = self.before.iter().map(|p| p.samples.len()).sum();
                    while held > keep
                        && let Some(old) = self.before.pop_front()
                    {
                        held -= old.samples.len();
                    }
                }
            }
        }
        if self.since.is_some() && self.recognizer.decode() {
            let done = self.recognizer.is_endpoint();
            changed |= self.update(done, now);
            if done {
                self.recognizer.reset();
            }
        }
        changed
    }

    /// It is quiet: gets the last word out and stops listening.
    fn finish(&mut self, now: Instant) -> bool {
        if self.since.is_none() {
            return false;
        }
        let silence = vec![0.0; (FLUSH_S * self.rate as f32) as usize];
        self.recognizer.accept(self.rate, &silence);
        self.recognizer.decode();
        let changed = self.update(true, now);
        self.since = None;
        changed
    }

    fn ns(&self, samples: usize) -> u64 {
        samples as u64 * 1_000_000_000 / u64::from(self.rate.max(1))
    }

    /// Takes over what the recogniser has. The last word may go on until
    /// another one follows or the caption ends.
    fn update(&mut self, done: bool, now: Instant) -> bool {
        let tokens = self.recognizer.tokens();
        if tokens.is_empty() && self.caption.words.is_empty() {
            return false;
        }
        let since = self.since.unwrap_or_default();
        let heard = words(&tokens, since);
        let texts: Vec<String> = heard.iter().map(|w| w.0.clone()).collect();
        let shown = self.hidden.apply(&texts, !done);
        let words: Vec<CaptionWord> = (shown.into_iter().zip(&heard).enumerate())
            .map(|(i, (text, &(_, from, to)))| CaptionWord {
                text,
                from,
                to,
                shown: self.caption.words.get(i).map_or(now, |w| w.shown),
            })
            .collect();
        let same = (words.iter().map(|w| &w.text)).eq(self.caption.words.iter().map(|w| &w.text));
        if same && !done {
            return false;
        }
        self.caption.words = words;
        self.caption.done = done;
        let id = self.caption.id;
        if done {
            let next = Caption {
                id: id + 1,
                words: Vec::new(),
                done: false,
            };
            self.feed
                .put(self.round, std::mem::replace(&mut self.caption, next));
        } else {
            self.feed.put(self.round, self.caption.clone());
        }
        true
    }
}

/// Puts tokens together to words, each with when it began and ended.
fn words(tokens: &[SpeechToken], since: u64) -> Vec<(String, u64, u64)> {
    let mut words: Vec<(String, u64, u64)> = Vec::new();
    // The space before a word can also be a token of its own.
    let mut begins = true;
    for token in tokens {
        let at = since + (f64::from(token.at.max(0.0)) * 1e9) as u64;
        begins |= token.text.starts_with(' ');
        let text = token.text.trim();
        if text.is_empty() {
            continue;
        }
        if std::mem::take(&mut begins) {
            if let Some(last) = words.last_mut() {
                last.2 = last.2.min(at.max(last.1));
            }
            words.push((text.to_owned(), at, at + TAIL_NS));
        } else if let Some(last) = words.last_mut() {
            last.0.push_str(text);
            // Punctuation comes with the pause after the word.
            if text.contains(char::is_alphanumeric) {
                last.2 = at + TAIL_NS;
            }
        }
    }
    words
}

/// Tells speech from quiet by its level.
#[derive(Debug, Default)]
struct Gate {
    /// The level of recent pieces, with their length in seconds.
    recent: VecDeque<(f32, f32)>,
    /// Seconds left to stay open.
    hold: f32,
}

impl Gate {
    fn pass(&mut self, samples: &[f32], rate: u32) -> bool {
        let length = samples.len() as f32 / rate.max(1) as f32;
        let power = samples
            .iter()
            .map(|s| f64::from(*s) * f64::from(*s))
            .sum::<f64>()
            / samples.len().max(1) as f64;
        let db = (10.0 * power.max(1e-12).log10()) as f32;
        self.recent.push_back((db, length));
        let mut covered: f32 = self.recent.iter().map(|r| r.1).sum();
        while covered > FLOOR_S
            && let Some(old) = self.recent.pop_front()
        {
            covered -= old.1;
        }
        let floor = self
            .recent
            .iter()
            .map(|r| r.0)
            .fold(f32::INFINITY, f32::min);
        if db > (floor + MARGIN_DB).clamp(NEVER_DB, ALWAYS_DB) {
            self.hold = HOLD_S;
        } else {
            self.hold = (self.hold - length).max(0.0);
        }
        self.hold > 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 1000;
    const S: u64 = 1_000_000_000;

    /// "Recognises" a word a second of loud sound, and says how much of
    /// it there was.
    #[derive(Default)]
    struct Fake {
        script: Vec<&'static str>,
        /// Samples heard since the restart, and before the last reset.
        heard: usize,
        before: usize,
        given: usize,
        fresh: bool,
        restarts: usize,
    }

    impl Recognize for Fake {
        fn accept(&mut self, _rate: u32, samples: &[f32]) {
            self.heard += samples.len();
            self.fresh = true;
        }
        fn decode(&mut self) -> bool {
            std::mem::take(&mut self.fresh)
        }
        fn tokens(&self) -> Vec<SpeechToken> {
            let count = ((self.heard - self.before) / 1000).min(self.script.len() - self.given);
            (0..count)
                .map(|i| SpeechToken {
                    text: self.script[self.given + i].into(),
                    at: (self.before + i * 1000) as f32 / 1000.0,
                })
                .collect()
        }
        fn is_endpoint(&self) -> bool {
            false
        }
        fn reset(&mut self) {
            self.given += self.tokens().len();
            self.before = self.heard;
        }
        fn restart(&mut self) {
            self.given += self.tokens().len();
            (self.heard, self.before) = (0, 0);
            self.restarts += 1;
        }
    }

    fn sound(from: u64, ms: usize, level: f32) -> Vec<SoundPiece> {
        (0..ms / 100)
            .map(|i| SoundPiece {
                at: from + i as u64 * 100_000_000,
                samples: (0..100)
                    .map(|n| if n % 2 == 0 { level } else { -level })
                    .collect(),
            })
            .collect()
    }

    fn texts(feed: &CaptionFeed) -> Vec<String> {
        (feed.snapshot().1.iter())
            .map(|c| {
                c.words
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    }

    #[test]
    fn quiet_costs_nothing_and_ends_a_caption() {
        let feed = Arc::new(CaptionFeed::default());
        let fake = Fake {
            script: vec![" Hel", "lo", ",", " you", " there"],
            ..Fake::default()
        };
        let mut hearing = Hearing::new(fake, RATE, HiddenWords::default(), feed.clone(), 0);
        let now = Instant::now();
        assert!(!hearing.hear(&sound(10 * S, 3000, 0.0), now));
        assert_eq!(hearing.recognizer.heard, 0);
        // 2 s of speech, 0.4 s before it and 0.9 s of the quiet after.
        for piece in sound(13 * S, 2000, 0.3) {
            hearing.hear(&[piece], now);
        }
        assert_eq!(texts(&feed), ["Hello"]);
        hearing.hear(&sound(15 * S, 3000, 0.0), now);
        let captions = feed.snapshot().1;
        assert_eq!(texts(&feed), ["Hello, you"]);
        assert!(captions[0].done);
        // From when the recogniser began to listen.
        assert_eq!(captions[0].words[0].from, 13 * S - 400_000_000);
        // Quiet again: nothing more is recognised.
        let heard = hearing.recognizer.heard;
        assert!(!hearing.hear(&sound(18 * S, 3000, 0.0), now));
        assert_eq!(hearing.recognizer.heard, heard);
        // The next speech starts anew and is the next caption.
        hearing.hear(&sound(21 * S, 1000, 0.3), now);
        assert_eq!(hearing.recognizer.restarts, 2);
        assert_eq!(texts(&feed), ["Hello, you", "there"]);
    }

    #[test]
    fn a_gap_in_the_sound_ends_a_caption() {
        let feed = Arc::new(CaptionFeed::default());
        let fake = Fake {
            script: vec![" one", " two", " three"],
            ..Fake::default()
        };
        let mut hearing = Hearing::new(fake, RATE, HiddenWords::default(), feed.clone(), 0);
        let now = Instant::now();
        hearing.hear(&sound(S, 1000, 0.3), now);
        hearing.hear(&sound(9 * S, 1000, 0.3), now);
        assert_eq!(texts(&feed), ["one", "two"]);
        assert_eq!(feed.snapshot().1[1].words[0].from, 9 * S);
    }

    #[test]
    fn hidden_words_never_show() {
        let feed = Arc::new(CaptionFeed::default());
        let fake = Fake {
            script: vec![" oh", " da", "mn", " it"],
            ..Fake::default()
        };
        let hidden = HiddenWords::new(&["damn".into()]);
        let mut hearing = Hearing::new(fake, RATE, hidden, feed.clone(), 0);
        let mut seen = Vec::new();
        for piece in sound(S, 4000, 0.3) {
            if hearing.hear(&[piece], Instant::now()) {
                seen.extend(texts(&feed));
            }
        }
        // "da" was held back, and "it" after it is a word of its own.
        assert_eq!(seen, ["oh", "oh ***", "oh *** it"]);
    }

    #[test]
    fn gate_follows_the_room() {
        let tone = |level: f32| sound(0, 100, level).remove(0).samples;
        let mut gate = Gate::default();
        assert!(!gate.pass(&tone(0.0), RATE));
        assert!(gate.pass(&tone(0.005), RATE)); // −46 dB in a silent room
        let mut gate = Gate::default();
        for _ in 0..100 {
            gate.pass(&tone(0.005), RATE); // a fan at −46 dB
        }
        assert!(!gate.pass(&tone(0.006), RATE));
        assert!(gate.pass(&tone(0.02), RATE));
        // It stays open for a second after the last loud moment.
        assert!((0..9).all(|_| gate.pass(&tone(0.005), RATE)));
        assert!(!(0..2).all(|_| gate.pass(&tone(0.005), RATE)));
    }

    #[test]
    fn tokens_become_timed_words() {
        let token = |text: &str, at| SpeechToken {
            text: text.into(),
            at,
        };
        let tokens = [
            token(" Hal", 0.5),
            token("lo", 0.7),
            token(",", 1.6),
            token(" du", 2.0),
            token(" ", 2.4),
            token("da", 2.5),
        ];
        let words = words(&tokens, S);
        let ms = |ns: u64| (ns + 500_000) / 1_000_000;
        let rounded: Vec<_> = (words.iter())
            .map(|(text, from, to)| (text.as_str(), ms(*from), ms(*to)))
            .collect();
        assert_eq!(
            rounded,
            [
                ("Hallo,", 1500, 2000),
                ("du", 3000, 3300),
                ("da", 3500, 3800)
            ]
        );
    }
}
