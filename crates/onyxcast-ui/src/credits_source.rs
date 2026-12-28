//! The end credits (`docs/concept.md` §5.37): a source type ("End Credits"
//! in the Add list) that lets everyone who supported this stream roll by.
//! Every one has a thread that draws while the credits roll and can be
//! seen, and sleeps otherwise.

use std::sync::Arc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    CREDITS_SOURCE, Frame, FrameSink, FrameSource, FrameSourceType, Setting, SettingsView,
};
use onyxcast_i18n::tr;

use crate::draw::Canvas;
use crate::look::{Align, Look, Pen, Shared, backdrop, ink};
use crate::names::{Did, Names, NamesFeed, Supporter, samples};

/// How often the picture moves.
const TICK: Duration = Duration::from_micros(16_667);
/// The longest sleep; a change wakes the thread before.
const SLEEP: Duration = Duration::from_secs(3600);
/// The title's and headings' size, compared to the names'.
const TITLE: f32 = 1.6;
const HEADING: f32 = 0.75;

/// The kinds of support with their setting and heading, in the order they
/// roll by.
fn parts() -> [(Did, &'static str, &'static str); 6] {
    [
        (Did::Follow, "follows", tr!("New followers")),
        (Did::Sub, "subs", tr!("Subscribers")),
        (Did::Gift, "gifts", tr!("Gifted subs")),
        (Did::Cheer, "bits", tr!("Bits")),
        (Did::Tip, "tips", tr!("Tips")),
        (Did::Raid, "raids", tr!("Raids")),
    ]
}

/// The end credits source type, with the names in `feed`.
pub(crate) fn source_type(feed: Arc<NamesFeed>) -> FrameSourceType {
    let mut settings = vec![
        Setting::Button {
            name: "play",
            label: tr!("Play from the beginning"),
        },
        Setting::Button {
            name: "sample",
            label: tr!("Play with sample names"),
        },
        Setting::Text {
            name: "title",
            label: tr!("Title"),
            multiline: false,
            default: tr!("Thanks for watching!"),
        },
        Setting::Text {
            name: "closing",
            label: tr!("Text at the end"),
            multiline: true,
            default: tr!("See you next time!"),
        },
    ];
    settings.extend(parts().map(|(_, name, label)| Setting::Bool {
        name,
        label,
        default: true,
    }));
    settings.extend([
        Setting::Bool {
            name: "amounts",
            label: tr!("Show amounts"),
            default: false,
        },
        Setting::Bool {
            name: "again",
            label: tr!("Start again at the end"),
            default: false,
        },
        Setting::Int {
            name: "speed",
            label: tr!("Speed"),
            min: 20,
            max: 400,
            step: 5,
            suffix: " px/s",
            default: 90,
        },
        Setting::Int {
            name: "width",
            label: tr!("Width"),
            min: 200,
            max: 3840,
            step: 10,
            suffix: " px",
            default: 960,
        },
        Setting::Int {
            name: "height",
            label: tr!("Height"),
            min: 200,
            max: 2160,
            step: 10,
            suffix: " px",
            default: 1080,
        },
    ]);
    settings.extend(Look::settings(44, true, None));
    settings.push(Setting::Color {
        name: "heading_color",
        label: tr!("Colour of the headings"),
        // The accent colour #7C5CFF, lighter.
        default: 0xFFFF_9FB4,
    });
    FrameSourceType {
        id: CREDITS_SOURCE,
        name: tr!("End Credits"),
        settings,
        hides: None,
        gpu: false,
        linear: false,
        create: Arc::new(move |sink| -> Box<dyn FrameSource> {
            let shared = Shared::new(State::default());
            let (own, feed) = (shared.clone(), feed.clone());
            let _ = std::thread::Builder::new()
                .name("Credits source".into())
                .spawn(move || draw_loop(&own, &feed, &sink));
            Box::new(CreditsSource(shared))
        }),
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Style {
    title: String,
    closing: String,
    /// The kinds shown.
    kinds: Vec<Did>,
    amounts: bool,
    again: bool,
    speed: f32,
    width: u32,
    height: u32,
    look: Look,
    /// 0xAABBGGRR, like OBS.
    heading: u32,
}

impl Style {
    fn from_settings(s: &SettingsView<'_>) -> Self {
        let int = |name: &str, min: i64, max: i64| s.int(name).clamp(min, max);
        let mut look = Look::from_settings(s);
        look.align = Align::Center;
        Self {
            title: s.string("title"),
            closing: s.string("closing"),
            kinds: (parts().iter())
                .filter(|(_, name, _)| s.bool(name))
                .map(|(did, ..)| *did)
                .collect(),
            amounts: s.bool("amounts"),
            again: s.bool("again"),
            speed: int("speed", 20, 400) as f32,
            width: int("width", 200, 3840) as u32,
            height: int("height", 200, 2160) as u32,
            look,
            heading: s.int("heading_color") as u32,
        }
    }
}

#[derive(Default)]
struct State {
    /// `None` until the settings came.
    style: Option<Style>,
    /// On the program or in a preview.
    seen: bool,
    /// Counts the starts: the thread begins anew when it changes.
    start: u64,
    sample: bool,
}

impl State {
    fn play(&mut self, sample: bool) {
        self.start += 1;
        self.sample = sample;
    }
}

struct CreditsSource(Arc<Shared<State>>);

impl FrameSource for CreditsSource {
    fn update(&mut self, settings: &SettingsView<'_>) {
        let style = Style::from_settings(settings);
        self.0.change(|state| state.style = Some(style));
    }

    fn live(&mut self, live: bool) {
        // From the beginning whenever the scene goes on stream.
        if live {
            self.0.change(|state| state.play(false));
        }
    }

    fn seen(&mut self, seen: bool) {
        self.0.change(|state| {
            if seen && !state.seen {
                state.play(false);
            }
            state.seen = seen;
        });
    }

    fn press(&mut self, name: &str) {
        match name {
            "play" => self.0.change(|state| state.play(false)),
            "sample" => self.0.change(|state| state.play(true)),
            _ => {}
        }
    }
}

impl Drop for CreditsSource {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// A source's drawing thread; ends when the source is destroyed.
fn draw_loop(shared: &Shared<State>, feed: &NamesFeed, sink: &FrameSink) {
    let mut pen = Pen::default();
    let mut roll: Option<Roll> = None;
    // Where the roll was drawn last; it moves by whole pixels.
    let mut drawn: Option<f32> = None;
    // The start and style the roll was made for.
    let mut made: Option<(u64, Style)> = None;
    let mut began = Instant::now();
    while let Some((version, (style, seen, start, sample))) =
        shared.read(|s| (s.style.clone(), s.seen, s.start, s.sample))
    {
        let Some(style) = style else {
            shared.wait(version, SLEEP);
            continue;
        };
        let now = Instant::now();
        if made.as_ref().is_none_or(|(s, _)| *s != start) {
            began = now;
        }
        if made.as_ref() != Some(&(start, style.clone())) {
            pen.take(&style.look);
            let names = feed.snapshot().1;
            let people = if sample { samples() } else { people(&names) };
            roll = Some(Roll::new(&mut pen, &style, &people));
            made = Some((start, style.clone()));
            drawn = None;
        }
        let Some(roll) = &roll else {
            return;
        };
        let (offset, moving) = roll.offset(&style, now.duration_since(began).as_secs_f32());
        let offset = offset.round();
        if seen && drawn != Some(offset) {
            sink.show(roll.draw(&mut pen, &style, offset));
            drawn = Some(offset);
        }
        if seen && moving {
            // Waiting for a change can't tell such short times.
            std::thread::sleep(TICK.saturating_sub(now.elapsed()));
        } else {
            shared.wait(version, SLEEP);
        }
    }
}

/// This stream's supporters. Who did something anonymously is only
/// thanked where that says something.
fn people(names: &Names) -> Vec<Supporter> {
    (names.session.people.iter())
        .filter(|p| !p.name.is_empty() || !matches!(p.did, Did::Follow | Did::Sub | Did::Raid))
        .cloned()
        .collect()
}

/// A line of the credits.
#[derive(Debug, PartialEq)]
struct Row {
    text: String,
    width: f32,
    px: f32,
    heading: bool,
    /// From the first line's top.
    top: f32,
    height: f32,
}

/// The credits, laid out.
#[derive(Debug, PartialEq)]
struct Roll {
    rows: Vec<Row>,
    height: f32,
    /// How far they roll until the closing text is in the middle.
    closing: f32,
}

impl Roll {
    fn new(pen: &mut Pen, style: &Style, people: &[Supporter]) -> Self {
        let px = style.look.px;
        let bold = style.look.bold;
        let room = style.width as f32 - 2.0 * (px * 0.35).round();
        let mut rows = Vec::new();
        let mut top = 0.0;
        let mut add = |text: &str, px: f32, heading: bool, top: &mut f32| {
            let text = onyxcast_core::clean_alert_text(text, 200);
            let text = pen.fit(&text, bold, px, room);
            let height = (px * 1.4).round();
            rows.push(Row {
                width: pen.width(&text, bold, px),
                text,
                px,
                heading,
                top: *top,
                height,
            });
            *top += height;
        };
        if !style.title.trim().is_empty() {
            add(&style.title, (px * TITLE).round(), false, &mut top);
        }
        for (did, _, heading) in parts() {
            let mut people = people.iter().filter(|p| p.did == did).peekable();
            if !style.kinds.contains(&did) || people.peek().is_none() {
                continue;
            }
            top += (px * 1.4).round();
            add(heading, (px * HEADING).round(), true, &mut top);
            for person in people {
                let name = person.shown_name();
                let text = if style.amounts && !matches!(did, Did::Follow | Did::Sub) {
                    format!("{name} · {}", person.shown_amount())
                } else {
                    name
                };
                add(&text, px, false, &mut top);
            }
        }
        let mut middle = top / 2.0;
        if !style.closing.trim().is_empty() {
            // So far below that the last names are gone when it stops.
            top += (style.height as f32 / 2.0 + px).round();
            let from = top;
            for line in style.closing.trim_end().lines() {
                add(line, px, false, &mut top);
            }
            middle = (from + top) / 2.0;
        }
        Self {
            rows,
            height: top,
            closing: style.height as f32 / 2.0 + middle,
        }
    }

    /// How far the credits have rolled after `seconds`, and whether they
    /// still move. They come in from below; the closing text stays in the
    /// middle, unless they start again.
    fn offset(&self, style: &Style, seconds: f32) -> (f32, bool) {
        let rolled = seconds * style.speed;
        if self.rows.is_empty() {
            (0.0, false)
        } else if style.again {
            let whole = style.height as f32 + self.height;
            (rolled % whole, true)
        } else {
            (rolled.min(self.closing), rolled < self.closing)
        }
    }

    fn draw(&self, pen: &mut Pen, style: &Style, offset: f32) -> Frame {
        let (width, height) = (style.width as f32, style.height as f32);
        let mut canvas = Canvas::new(style.width, style.height, [0; 4]);
        backdrop(&mut canvas, &style.look, (0.0, 0.0, width, height));
        // The lines move together: rounded once, not each for itself.
        let first = (height - offset).round();
        for row in &self.rows {
            let top = first + row.top;
            // A little more, for letters that stand out of their line.
            if top + row.height * 1.5 < 0.0 || top - row.height * 0.5 > height {
                continue;
            }
            let color = if row.heading {
                style.heading
            } else {
                style.look.text
            };
            let x = style.look.align.start(row.width, width);
            let ink = ink(&style.look, row.px, color);
            pen.line(&mut canvas, &row.text, ink, (x, top, row.height));
        }
        canvas.into_frame()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> Style {
        Style {
            title: "Thanks!".into(),
            closing: "Bye\nbye".into(),
            kinds: Did::ALL.to_vec(),
            amounts: false,
            again: false,
            speed: 100.0,
            width: 400,
            height: 300,
            look: Look {
                background: 0,
                align: Align::Center,
                ..Look::plain(20.0)
            },
            heading: 0xFF00_00FF,
        }
    }

    fn texts(roll: &Roll) -> Vec<&str> {
        roll.rows.iter().map(|r| r.text.as_str()).collect()
    }

    fn person(did: Did, name: &str, count: u32) -> Supporter {
        Supporter {
            did,
            name: name.into(),
            count,
            value: 0.0,
            currency: String::new(),
            amount: String::new(),
            at: 0,
        }
    }

    #[test]
    fn everyone_under_their_heading() {
        if crate::draw::fonts().first().is_none() {
            return;
        }
        let mut pen = Pen::default();
        let people = [
            person(Did::Cheer, "Bo", 1200),
            person(Did::Follow, "Ada", 0),
            person(Did::Raid, "Cy", 12),
            person(Did::Follow, "Di", 0),
        ];
        let roll = Roll::new(&mut pen, &style(), &people);
        assert_eq!(
            texts(&roll),
            [
                "Thanks!",
                "New followers",
                "Ada",
                "Di",
                "Bits",
                "Bo",
                "Raids",
                "Cy",
                "Bye",
                "bye"
            ]
        );
        let less = Style {
            kinds: vec![Did::Cheer],
            amounts: true,
            title: " ".into(),
            closing: String::new(),
            ..style()
        };
        let roll = Roll::new(&mut pen, &less, &people);
        assert_eq!(texts(&roll), ["Bits", "Bo · 1,200"]);
        // Nobody and nothing to say.
        let empty = Roll::new(&mut pen, &less, &[]);
        assert_eq!(empty.offset(&less, 5.0), (0.0, false));
    }

    #[test]
    fn rolls_up_and_stops_in_the_middle() {
        if crate::draw::fonts().first().is_none() {
            return;
        }
        let mut pen = Pen::default();
        let style = style();
        let roll = Roll::new(&mut pen, &style, &samples());
        let painted = |frame: &Frame| -> Option<(usize, usize)> {
            let row = frame.width as usize * 4;
            let rows: Vec<bool> = (frame.rgba.chunks(row))
                .map(|r| r.iter().any(|b| *b != 0))
                .collect();
            Some((
                rows.iter().position(|r| *r)?,
                rows.iter().rposition(|r| *r)?,
            ))
        };
        // Nothing yet, then the title comes in from below.
        let (offset, moving) = roll.offset(&style, 0.0);
        assert!(moving);
        assert_eq!(painted(&roll.draw(&mut pen, &style, offset)), None);
        let (offset, _) = roll.offset(&style, 0.5);
        let (first, _) = painted(&roll.draw(&mut pen, &style, offset)).unwrap();
        assert!((250..300).contains(&first), "{first}");
        // At the end the closing text stands in the middle, alone.
        let (offset, moving) = roll.offset(&style, 1e4);
        assert!(!moving);
        let (first, last) = painted(&roll.draw(&mut pen, &style, offset)).unwrap();
        let middle = (first + last) / 2;
        assert!((135..165).contains(&middle), "{first}..{last}");
        // Or it all begins again.
        let again = Style {
            again: true,
            ..style
        };
        let whole = (again.height as f32 + roll.height) / again.speed;
        let (offset, moving) = roll.offset(&again, whole + 0.5);
        assert!(moving && (offset - 50.0).abs() < 1.0, "{offset}");
    }

    #[test]
    fn the_anonymous_are_thanked_for_gifts() {
        let mut names = Names::default();
        names.session.people = vec![
            person(Did::Follow, "", 0),
            person(Did::Gift, "", 5),
            person(Did::Sub, "Ada", 1),
        ];
        let kinds: Vec<Did> = people(&names).iter().map(|p| p.did).collect();
        assert_eq!(kinds, [Did::Gift, Did::Sub]);
    }
}
