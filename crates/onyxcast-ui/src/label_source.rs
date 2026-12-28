//! Stream labels (`docs/concept.md` §5.37): a source type ("Stream Label"
//! in the Add list) that says who followed, subscribed or tipped last, or
//! lists the latest events. Every one has a thread that draws when a name
//! changes, and sleeps otherwise.

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use onyxcast_core::{
    Frame, FrameSink, FrameSource, FrameSourceType, LABEL_SOURCE, MAX_VALUE, Setting, SettingsView,
    fill_placeholders,
};
use onyxcast_i18n::{integer_in, language, tr};

use crate::draw::Canvas;
use crate::look::{Align, Look, Pen, backdrop, ink};
use crate::names::{Did, Names, NamesFeed, RECENT, Supporter, samples};

/// How long samples show in an empty list after a setting was changed.
const SAMPLE: Duration = Duration::from_secs(4);
/// The longest sleep; the feed wakes the thread before.
const SLEEP: Duration = Duration::from_secs(3600);

/// What a label shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shows {
    Latest(Did),
    /// Who tipped most in this stream.
    TopTip,
    /// How many followed in this stream.
    Follows,
    Subs,
    /// The latest events, one below the other.
    Events,
}

impl Shows {
    const ALL: [Self; 10] = [
        Self::Latest(Did::Follow),
        Self::Latest(Did::Sub),
        Self::Latest(Did::Gift),
        Self::Latest(Did::Tip),
        Self::Latest(Did::Cheer),
        Self::Latest(Did::Raid),
        Self::TopTip,
        Self::Follows,
        Self::Subs,
        Self::Events,
    ];

    fn id(self) -> &'static str {
        match self {
            Self::Latest(Did::Follow) => "follower",
            Self::Latest(Did::Sub) => "sub",
            Self::Latest(Did::Gift) => "gift",
            Self::Latest(Did::Tip) => "tip",
            Self::Latest(Did::Cheer) => "cheer",
            Self::Latest(Did::Raid) => "raid",
            Self::TopTip => "top_tip",
            Self::Follows => "follow_count",
            Self::Subs => "sub_count",
            Self::Events => "events",
        }
    }

    fn from_id(id: &str) -> Self {
        (Self::ALL.into_iter().find(|s| s.id() == id)).unwrap_or(Self::Latest(Did::Follow))
    }

    fn label(self) -> &'static str {
        match self {
            Self::Latest(Did::Follow) => tr!("Latest follower"),
            Self::Latest(Did::Sub) => tr!("Latest subscriber"),
            Self::Latest(Did::Gift) => tr!("Latest gifted subs"),
            Self::Latest(Did::Tip) => tr!("Latest tip"),
            Self::Latest(Did::Cheer) => tr!("Latest bits"),
            Self::Latest(Did::Raid) => tr!("Latest raid"),
            Self::TopTip => tr!("Highest tips of this stream"),
            Self::Follows => tr!("New followers of this stream"),
            Self::Subs => tr!("Subs of this stream"),
            Self::Events => tr!("List of the latest events"),
        }
    }

    /// What it says unless the user wrote something.
    fn wording(self) -> &'static str {
        match self {
            Self::Latest(Did::Follow) => tr!("Latest follower: {name}"),
            Self::Latest(Did::Sub) => tr!("Latest sub: {name}"),
            Self::Latest(Did::Gift) => tr!("Latest gifted subs: {name} ({amount})"),
            Self::Latest(Did::Tip) => tr!("Latest tip: {name} ({amount})"),
            Self::Latest(Did::Cheer) => tr!("Latest bits: {name} ({amount})"),
            Self::Latest(Did::Raid) => tr!("Latest raid: {name} ({amount})"),
            Self::TopTip => tr!("Highest tips: {name} ({amount})"),
            Self::Follows => tr!("New followers: {amount}"),
            Self::Subs => tr!("Subs: {amount}"),
            Self::Events => "",
        }
    }
}

/// The label source type, showing what is in `feed`.
pub(crate) fn source_type(feed: Arc<NamesFeed>) -> FrameSourceType {
    let mut settings = vec![
        Setting::Choice {
            name: "shows",
            label: tr!("Shows"),
            choices: Shows::ALL.map(|s| (s.id(), s.label())).to_vec(),
            default: Shows::Latest(Did::Follow).id(),
        },
        Setting::Text {
            name: "text",
            label: tr!("Own text, with {name} and {amount}"),
            multiline: false,
            default: "",
        },
        Setting::Int {
            name: "lines",
            label: tr!("Lines"),
            min: 1,
            max: RECENT as i32,
            step: 1,
            suffix: "",
            default: 5,
        },
        Setting::Int {
            name: "width",
            label: tr!("Width"),
            min: 100,
            max: 3840,
            step: 10,
            suffix: " px",
            default: 700,
        },
    ];
    settings.extend(Look::settings(40, true, Some(Align::Left)));
    settings.push(Setting::Button {
        name: "forget",
        label: tr!("Clear what it shows"),
    });
    FrameSourceType {
        id: LABEL_SOURCE,
        name: tr!("Stream Label"),
        settings,
        hides: Some(|settings, name| hides(Shows::from_id(&settings.string("shows")), name)),
        gpu: false,
        linear: false,
        create: Arc::new(move |sink| -> Box<dyn FrameSource> {
            let (style, styles) = mpsc::channel();
            let source = LabelSource {
                feed: feed.clone(),
                shows: Mutex::new(Shows::Events),
                style: Some(style),
            };
            let feed = feed.clone();
            let _ = std::thread::Builder::new()
                .name("Label source".into())
                .spawn(move || draw_loop(&feed, &styles, &sink));
            Box::new(source)
        }),
    }
}

/// Which settings have no effect.
fn hides(shows: Shows, name: &str) -> bool {
    match name {
        "lines" => shows != Shows::Events,
        "text" => shows == Shows::Events,
        // The numbers of a stream go with its end credits.
        "forget" => matches!(shows, Shows::TopTip | Shows::Follows | Shows::Subs),
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Style {
    shows: Shows,
    /// Empty: Onyxcast's wording.
    text: String,
    lines: usize,
    width: u32,
    look: Look,
}

impl Style {
    fn from_settings(s: &SettingsView<'_>) -> Self {
        Self {
            shows: Shows::from_id(&s.string("shows")),
            text: onyxcast_core::clean_alert_text(&s.string("text"), 100),
            lines: s.int("lines").clamp(1, RECENT as i64) as usize,
            width: s.int("width").clamp(100, 3840) as u32,
            look: Look::from_settings(s),
        }
    }

    fn rows(&self) -> usize {
        if self.shows == Shows::Events {
            self.lines
        } else {
            1
        }
    }
}

struct LabelSource {
    feed: Arc<NamesFeed>,
    shows: Mutex<Shows>,
    /// `Some` until it is dropped.
    style: Option<Sender<Style>>,
}

impl FrameSource for LabelSource {
    fn update(&mut self, settings: &SettingsView<'_>) {
        let new = Style::from_settings(settings);
        if let Ok(mut shows) = self.shows.lock() {
            *shows = new.shows;
        }
        if let Some(style) = &self.style {
            let _ = style.send(new);
        }
        self.feed.touch();
    }

    fn press(&mut self, name: &str) {
        let shows = self.shows.lock().map_or(Shows::Subs, |s| *s);
        match shows {
            _ if name != "forget" => {}
            Shows::Latest(did) => self.feed.forget(did),
            Shows::Events => self.feed.forget_recent(),
            Shows::TopTip | Shows::Follows | Shows::Subs => {}
        }
    }
}

impl Drop for LabelSource {
    fn drop(&mut self) {
        // The thread sees that it is over once it wakes.
        self.style = None;
        self.feed.touch();
    }
}

/// A source's drawing thread; ends when the source is destroyed.
fn draw_loop(feed: &NamesFeed, styles: &Receiver<Style>, sink: &FrameSink) {
    let Ok(mut style) = styles.recv() else {
        return;
    };
    let mut pen = Pen::default();
    let mut sample_until: Option<Instant> = None;
    let mut last: Option<Frame> = None;
    loop {
        // Before the settings: a change after this ends the wait below.
        let (version, names) = feed.snapshot();
        loop {
            match styles.try_recv() {
                Ok(new) if new == style => {}
                Ok(new) => {
                    style = new;
                    sample_until = Some(Instant::now() + SAMPLE);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let left = sample_until.and_then(|until| until.checked_duration_since(Instant::now()));
        let mut rows = texts(&style, &names);
        let mut sleep = SLEEP;
        // Nobody can place or style what isn't there.
        if rows.is_empty()
            && let Some(left) = left
        {
            rows = (samples().iter().rev().step_by(5).take(style.lines))
                .map(Supporter::line)
                .collect();
            sleep = left + Duration::from_millis(1);
        }
        pen.take(&style.look);
        let frame = draw(&mut pen, &style, &rows);
        if last.as_ref() != Some(&frame) {
            sink.show(frame.clone());
            last = Some(frame);
        }
        feed.wait(version, sleep);
    }
}

/// What the label says now, line by line. A name that isn't known yet is a
/// dash.
fn texts(style: &Style, names: &Names) -> Vec<String> {
    let session = &names.session;
    let nobody = || ("–".to_owned(), "–".to_owned());
    let who = |s: &Supporter| (s.shown_name(), s.shown_amount());
    let number = |n: u32| (String::new(), integer_in(language(), i64::from(n)));
    let (name, amount) = match style.shows {
        Shows::Events => {
            return (names.recent.iter().take(style.lines))
                .map(Supporter::line)
                .collect();
        }
        Shows::Latest(did) => names.latest(did).map_or_else(nobody, who),
        Shows::TopTip => session.top_tip().map_or_else(nobody, who),
        Shows::Follows => number(session.follows),
        Shows::Subs => number(session.subs),
    };
    let own = !style.text.is_empty();
    let text = if own {
        style.text.as_str()
    } else {
        style.shows.wording()
    };
    if !own && name == "–" {
        // "Latest tip: –" rather than "– (–)".
        let text = text.replace(" ({amount})", "");
        return vec![text.replace("{name}", "–")];
    }
    vec![fill_placeholders(
        text,
        MAX_VALUE,
        |placeholder| match placeholder {
            "name" => Some(name.clone()),
            "amount" => Some(amount.clone()),
            _ => None,
        },
    )]
}

/// The lines from the top, each on a box of its own.
fn draw(pen: &mut Pen, style: &Style, rows: &[String]) -> Frame {
    let look = &style.look;
    let (bold, px) = (look.bold, look.px);
    let line_h = (px * 1.4).round();
    let side = (px * 0.35).round();
    let width = style.width as f32;
    let mut canvas = Canvas::new(style.width, line_h as u32 * style.rows() as u32, [0; 4]);
    let ink = ink(look, px, look.text);
    let mut top = 0.0;
    for row in rows {
        let row = pen.fit(row, bold, px, width - 2.0 * side);
        let box_w = (pen.width(&row, bold, px) + 2.0 * side).ceil().min(width);
        let x = look.align.start(box_w, width);
        backdrop(&mut canvas, look, (x, top, box_w, line_h));
        pen.line(&mut canvas, &row, ink, (x + side, top, line_h));
        top += line_h;
    }
    canvas.into_frame()
}

#[cfg(test)]
mod tests {
    use onyxcast_services::{Activity, ActivityKind, Service};

    use super::*;

    fn style(shows: Shows) -> Style {
        Style {
            shows,
            text: String::new(),
            lines: 3,
            width: 300,
            look: Look::plain(20.0),
        }
    }

    fn feed() -> NamesFeed {
        let feed = NamesFeed::default();
        let events = [
            ("Ada", ActivityKind::Follow),
            ("Bo", ActivityKind::GiftSubs { tier: 1, count: 5 }),
            ("{amount}", ActivityKind::Raid { viewers: 12 }),
        ];
        for (at, (user, kind)) in events.into_iter().enumerate() {
            let activity = Activity {
                service: Service::Twitch,
                user: Some(user.into()),
                message: String::new(),
                channel: None,
                at: std::time::SystemTime::UNIX_EPOCH,
                kind,
            };
            feed.activity(&activity, at as i64);
        }
        feed
    }

    #[test]
    fn what_a_label_says() {
        let names = feed().snapshot().1;
        let says = |shows| texts(&style(shows), &names).join("|");
        assert_eq!(says(Shows::Latest(Did::Follow)), "Latest follower: Ada");
        assert_eq!(says(Shows::Latest(Did::Gift)), "Latest gifted subs: Bo (5)");
        // A name is never read as a placeholder.
        assert_eq!(says(Shows::Latest(Did::Raid)), "Latest raid: {amount} (12)");
        assert_eq!(says(Shows::Latest(Did::Tip)), "Latest tip: –");
        assert_eq!(says(Shows::Follows), "New followers: 1");
        assert_eq!(says(Shows::Subs), "Subs: 5");
        assert_eq!(
            says(Shows::Events),
            "{amount} raided with 12 viewers|Bo gifted 5 subs|Ada followed"
        );
        let mut own = style(Shows::Latest(Did::Gift));
        own.text = "♥ {Name} × {amount} {else}".into();
        assert_eq!(texts(&own, &names), ["♥ Bo × 5 {else}"]);
    }

    #[test]
    fn every_choice_has_its_own_id() {
        for shows in Shows::ALL {
            assert_eq!(Shows::from_id(shows.id()), shows);
            // Its wording has nothing but these placeholders.
            let rest = shows
                .wording()
                .replace("{name}", "")
                .replace("{amount}", "");
            assert!(!rest.contains('{'), "{rest}");
        }
        assert_eq!(Shows::from_id(""), Shows::Latest(Did::Follow));
        assert!(hides(Shows::Events, "text") && !hides(Shows::Events, "lines"));
    }

    #[test]
    fn stays_inside_its_width() {
        if crate::draw::fonts().first().is_none() {
            return;
        }
        let mut pen = Pen::default();
        let long = vec!["Somebody with a very long name indeed followed".to_owned()];
        let frame = draw(&mut pen, &style(Shows::Events), &long);
        assert_eq!((frame.width, frame.height), (300, 84));
        // The first line is filled, the others are empty.
        let row = 300 * 4;
        assert!(frame.rgba[14 * row..15 * row].iter().any(|b| *b != 0));
        assert!(frame.rgba[28 * row..].iter().all(|b| *b == 0));
    }
}
