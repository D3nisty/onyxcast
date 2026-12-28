//! The sub train (`docs/concept.md` §5.49): a source type ("Sub Train" in
//! the Add list) that grows by a wagon with every sub. If nobody follows
//! within the time that its bar shows, it is gone. Every one has a thread
//! that draws while a train runs, and sleeps otherwise.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use onyxcast_core::{
    Frame, FrameSink, FrameSource, FrameSourceType, MAX_VALUE, Setting, SettingsView, TRAIN_SOURCE,
    fill_placeholders,
};
use onyxcast_i18n::{integer_in, language, tr};

use crate::draw::{Canvas, rgba};
use crate::look::{Align, Look, Pen, backdrop, ink};
use crate::names::{Did, Moment, NamesFeed};

/// How long the example shows after a setting was changed.
const SAMPLE: Duration = Duration::from_secs(4);
/// The same for a new source, and for its button.
const LONG_SAMPLE: Duration = Duration::from_secs(15);
/// The longest sleep; the feed wakes the thread before.
const SLEEP: Duration = Duration::from_secs(3600);
/// The shortest time between two pictures.
const STEP: Duration = Duration::from_millis(100);

/// What makes the train longer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Counts {
    Subs,
    Follows,
    All,
}

impl Counts {
    const ALL: [Self; 3] = [Self::Subs, Self::Follows, Self::All];

    fn id(self) -> &'static str {
        match self {
            Self::Subs => "subs",
            Self::Follows => "follows",
            Self::All => "all",
        }
    }

    fn from_id(id: &str) -> Self {
        (Self::ALL.into_iter().find(|c| c.id() == id)).unwrap_or(Self::Subs)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Subs => tr!("Subs and gifted subs"),
            Self::Follows => tr!("New followers"),
            Self::All => tr!("Every kind of support"),
        }
    }

    /// What the train says unless the user wrote something.
    fn wording(self) -> &'static str {
        match self {
            Self::Subs => tr!("Sub train: {count} · {name}"),
            Self::Follows => tr!("Follower train: {count} · {name}"),
            Self::All => tr!("Support train: {count} · {name}"),
        }
    }

    /// How many wagons this brings.
    fn wagons(self, moment: &Moment) -> u32 {
        match (self, moment.did) {
            (Self::Subs | Self::All, Did::Gift) => moment.count.max(1),
            (Self::Subs, Did::Sub) | (Self::Follows, Did::Follow) | (Self::All, _) => 1,
            _ => 0,
        }
    }
}

/// The sub train source type, fed by `feed`.
pub(crate) fn source_type(feed: Arc<NamesFeed>) -> FrameSourceType {
    let mut settings = vec![
        Setting::Choice {
            name: "counts",
            label: tr!("Grows with"),
            choices: Counts::ALL.map(|c| (c.id(), c.label())).to_vec(),
            default: Counts::Subs.id(),
        },
        Setting::Int {
            name: "seconds",
            label: tr!("Time for the next one"),
            min: 10,
            max: 1800,
            step: 10,
            suffix: " s",
            default: 300,
        },
        Setting::Int {
            name: "from",
            label: tr!("Shows from this length on"),
            min: 1,
            max: 50,
            step: 1,
            suffix: "",
            default: 2,
        },
        Setting::Text {
            name: "text",
            label: tr!("Own text, with {count} and {name}"),
            multiline: false,
            default: "",
        },
        Setting::Bool {
            name: "picture",
            label: tr!("Draw the train"),
            default: true,
        },
        Setting::Color {
            name: "train_color",
            label: tr!("Colour of the train"),
            default: 0xFFFF_5C7C,
        },
        Setting::Int {
            name: "width",
            label: tr!("Width"),
            min: 200,
            max: 3840,
            step: 10,
            suffix: " px",
            default: 900,
        },
    ];
    settings.extend(Look::settings(40, true, Some(Align::Center)));
    settings.push(Setting::Button {
        name: "sample",
        label: tr!("Show an example"),
    });
    FrameSourceType {
        id: TRAIN_SOURCE,
        name: tr!("Sub Train"),
        settings,
        hides: None,
        gpu: false,
        linear: false,
        create: Arc::new(move |sink| -> Box<dyn FrameSource> {
            let (orders, inbox) = mpsc::channel();
            let source = TrainSource {
                feed: feed.clone(),
                orders: Some(orders),
            };
            let feed = feed.clone();
            let _ = std::thread::Builder::new()
                .name("Train source".into())
                .spawn(move || draw_loop(&feed, &inbox, &sink));
            Box::new(source)
        }),
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Style {
    counts: Counts,
    /// How long the train waits for the next one.
    wait: Duration,
    from: u32,
    /// Empty: Onyxcast's wording.
    text: String,
    picture: bool,
    color: u32,
    width: u32,
    look: Look,
}

impl Style {
    fn from_settings(s: &SettingsView<'_>) -> Self {
        Self {
            counts: Counts::from_id(&s.string("counts")),
            wait: Duration::from_secs(s.int("seconds").clamp(10, 1800) as u64),
            from: s.int("from").clamp(1, 50) as u32,
            text: onyxcast_core::clean_alert_text(&s.string("text"), 100),
            picture: s.bool("picture"),
            color: s.int("train_color") as u32,
            width: s.int("width").clamp(200, 3840) as u32,
            look: Look::from_settings(s),
        }
    }
}

enum Order {
    Style(Style),
    Sample,
}

struct TrainSource {
    feed: Arc<NamesFeed>,
    /// `Some` until it is dropped.
    orders: Option<Sender<Order>>,
}

impl TrainSource {
    fn send(&self, order: Order) {
        if let Some(orders) = &self.orders {
            let _ = orders.send(order);
        }
        self.feed.touch();
    }
}

impl FrameSource for TrainSource {
    fn update(&mut self, settings: &SettingsView<'_>) {
        self.send(Order::Style(Style::from_settings(settings)));
    }

    fn press(&mut self, name: &str) {
        if name == "sample" {
            self.send(Order::Sample);
        }
    }
}

impl Drop for TrainSource {
    fn drop(&mut self) {
        // The thread sees that it is over once it wakes.
        self.orders = None;
        self.feed.touch();
    }
}

/// A train on its way.
#[derive(Debug, Clone, PartialEq)]
struct Train {
    length: u32,
    /// Who came last.
    name: String,
    /// When it is gone, unless somebody comes.
    until: Instant,
}

/// The train that runs at `now`, however short.
fn train(moments: &[Moment], counts: Counts, wait: Duration, now: Instant) -> Option<Train> {
    let mut train: Option<Train> = None;
    for moment in moments {
        let wagons = counts.wagons(moment);
        if wagons == 0 {
            continue;
        }
        let before = (train.as_ref()).filter(|t| moment.at < t.until);
        train = Some(Train {
            length: before.map_or(0, |t| t.length).saturating_add(wagons),
            name: moment.name.clone(),
            until: moment.at + wait,
        });
    }
    train.filter(|t| now < t.until)
}

/// A source's drawing thread; ends when the source is destroyed.
fn draw_loop(feed: &NamesFeed, inbox: &Receiver<Order>, sink: &FrameSink) {
    let mut style: Option<Style> = None;
    let mut pen = Pen::default();
    let mut sample_until: Option<Instant> = None;
    let mut last: Option<Frame> = None;
    loop {
        // Before the orders: a change after this ends the wait below.
        let (version, live, moments) = feed.moments();
        loop {
            match inbox.try_recv() {
                Ok(Order::Style(new)) if style.as_ref() == Some(&new) => {}
                Ok(Order::Style(new)) => {
                    // A scene that comes up during a stream shows no example.
                    let long = match style {
                        None if live => None,
                        None => Some(LONG_SAMPLE),
                        Some(_) => Some(SAMPLE),
                    };
                    sample_until = long.map(|long| Instant::now() + long);
                    style = Some(new);
                }
                Ok(Order::Sample) => sample_until = Some(Instant::now() + LONG_SAMPLE),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let mut sleep = SLEEP;
        if let Some(style) = &style {
            let now = Instant::now();
            let running = train(&moments, style.counts, style.wait, now);
            let left = running.as_ref().map(|t| t.until - now);
            let mut shown = (running.filter(|t| t.length >= style.from))
                .map(|t| (t, left.unwrap_or_default().div_duration_f32(style.wait)));
            // Nobody can place or style what isn't there.
            if shown.is_none()
                && let Some(until) = sample_until.filter(|until| now < *until)
            {
                let example = Train {
                    length: style.from.max(4),
                    name: "Mika".into(),
                    until,
                };
                shown = Some((example, (until - now).div_duration_f32(LONG_SAMPLE)));
            }
            if shown.is_some() {
                sleep = (style.wait / style.width).clamp(STEP, Duration::from_secs(1));
            }
            pen.take(&style.look);
            let frame = draw(&mut pen, style, shown.as_ref());
            if last.as_ref() != Some(&frame) {
                sink.show(frame.clone());
                last = Some(frame);
            }
        }
        feed.wait(version, sleep);
    }
}

/// What the train says.
fn text(style: &Style, train: &Train) -> String {
    let own = Some(style.text.as_str()).filter(|t| !t.is_empty());
    let name = if train.name.is_empty() {
        tr!("Anonymous")
    } else {
        &train.name
    };
    fill_placeholders(
        own.unwrap_or(style.counts.wording()),
        MAX_VALUE,
        |placeholder| match placeholder {
            "count" => Some(integer_in(language(), i64::from(train.length))),
            "name" => Some(name.to_owned()),
            _ => None,
        },
    )
}

// --- Drawing -----------------------------------------------------------------------

/// How wide a wagon is and how far from the next, as parts of its height.
const WAGON: f32 = 1.35;
const GAP: f32 = 0.14;
/// The engine's width.
const ENGINE: f32 = 1.75;

/// The text, the train and the bar of the time left (0–1). Without a train
/// the picture is empty, but as big: nothing moves when one comes.
fn draw(pen: &mut Pen, style: &Style, shown: Option<&(Train, f32)>) -> Frame {
    let look = &style.look;
    let (bold, px) = (look.bold, look.px);
    let side = (px * 0.35).round();
    let line_h = (px * 1.4).round();
    let train_h = if style.picture {
        (px * 1.5).round()
    } else {
        0.0
    };
    let gap = if style.picture {
        (px * 0.2).round()
    } else {
        0.0
    };
    let bar_h = (px * 0.2).round().max(4.0);
    let width = style.width as f32;
    let height = line_h + train_h + gap + bar_h + side;
    let mut canvas = Canvas::new(style.width, height as u32, [0; 4]);
    let Some((train, left)) = shown else {
        return canvas.into_frame();
    };
    backdrop(&mut canvas, look, (0.0, 0.0, width, height));
    let room = width - 2.0 * side;

    let line = pen.fit(&text(style, train), bold, px, room);
    let x = side + look.align.start(pen.width(&line, bold, px), room);
    let words = ink(look, px, look.text);
    pen.line(&mut canvas, &line, words, (x, 0.0, line_h));

    if style.picture {
        draw_train(
            &mut canvas,
            style,
            train.length,
            (side, line_h, room, train_h),
        );
    }

    let [r, g, b, a] = rgba(style.color);
    let alpha = f32::from(a) / 255.0;
    let bar = (side, line_h + train_h + gap, room, bar_h);
    canvas.rounded(bar, bar_h / 2.0, [0, 0, 0], 0.45);
    let filled = (room * left.clamp(0.0, 1.0)).round();
    if filled > 0.0 {
        canvas.rounded((bar.0, bar.1, filled, bar_h), bar_h / 2.0, [r, g, b], alpha);
    }
    canvas.into_frame()
}

/// How many wagons fit in `room` behind the engine, `h` high.
fn fitting(room: f32, h: f32) -> u32 {
    ((room - ENGINE * h) / ((WAGON + GAP) * h)).floor().max(0.0) as u32
}

/// The engine in front, on the right, and as many wagons as there is room
/// for. The first one of the train is the engine.
fn draw_train(
    canvas: &mut Canvas,
    style: &Style,
    length: u32,
    (left, top, room, h): (f32, f32, f32, f32),
) {
    let wagons = length.saturating_sub(1).min(fitting(room, h));
    let whole = ENGINE * h + wagons as f32 * (WAGON + GAP) * h;
    let mut x = left + style.look.align.start(whole.min(room), room);
    let [r, g, b, a] = rgba(style.color);
    let alpha = f32::from(a) / 255.0;
    let body = [r, g, b];
    // Darker for what is behind, lighter for the windows.
    let dark = body.map(|c| (f32::from(c) * 0.55) as u8);
    let light = body.map(|c| c + (f32::from(255 - c) * 0.75) as u8);
    let wheel = h * 0.26;
    let floor = top + h - wheel * 0.55;
    let wheels = |canvas: &mut Canvas, x: f32| {
        let rect = (x - wheel / 2.0, top + h - wheel, wheel, wheel);
        canvas.rounded(rect, wheel / 2.0, dark, alpha);
        let hub = wheel * 0.4;
        let rect = (x - hub / 2.0, top + h - (wheel + hub) / 2.0, hub, hub);
        canvas.rounded(rect, hub / 2.0, light, alpha);
    };
    for _ in 0..wagons {
        let w = WAGON * h;
        let y = top + h * 0.3;
        // The coupling to the next.
        canvas.rounded(
            (
                x + w - h * 0.03,
                floor - h * 0.16,
                (GAP + 0.06) * h,
                h * 0.07,
            ),
            0.0,
            dark,
            alpha,
        );
        canvas.rounded((x, y, w, floor - y), h * 0.08, body, alpha);
        let pane = w * 0.2;
        for at in [0.13, 0.4, 0.67] {
            let rect = (x + w * at, y + h * 0.1, pane, h * 0.18);
            canvas.rounded(rect, h * 0.04, light, alpha);
        }
        wheels(canvas, x + w * 0.24);
        wheels(canvas, x + w * 0.76);
        x += (WAGON + GAP) * h;
    }
    let w = ENGINE * h;
    // The chimney, the boiler, the cab with its roof and window, the lamp.
    canvas.rounded(
        (x + w * 0.74, top + h * 0.12, w * 0.1, h * 0.3),
        h * 0.03,
        dark,
        alpha,
    );
    let boiler = top + h * 0.36;
    canvas.rounded(
        (x + w * 0.3, boiler, w * 0.64, floor - boiler),
        h * 0.16,
        body,
        alpha,
    );
    let cab = top + h * 0.1;
    canvas.rounded((x, cab, w * 0.42, floor - cab), h * 0.06, body, alpha);
    canvas.rounded(
        (x - h * 0.04, top + h * 0.04, w * 0.42 + h * 0.08, h * 0.1),
        h * 0.04,
        dark,
        alpha,
    );
    canvas.rounded(
        (x + w * 0.1, top + h * 0.22, w * 0.2, h * 0.24),
        h * 0.04,
        light,
        alpha,
    );
    canvas.rounded(
        (x + w * 0.89, boiler + h * 0.12, h * 0.12, h * 0.12),
        h * 0.06,
        light,
        alpha,
    );
    for at in [0.18, 0.5, 0.8] {
        wheels(canvas, x + w * at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn moment(did: Did, name: &str, count: u32, at: Instant) -> Moment {
        Moment {
            did,
            name: name.into(),
            count,
            at,
        }
    }

    fn style() -> Style {
        Style {
            counts: Counts::Subs,
            wait: Duration::from_secs(60),
            from: 2,
            text: String::new(),
            picture: true,
            color: 0xFFFF_5C7C,
            width: 400,
            look: Look::plain(20.0),
        }
    }

    #[test]
    fn a_train_grows_until_nobody_comes() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let wait = Duration::from_secs(60);
        let moments = [
            moment(Did::Sub, "Ada", 1, at(0)),
            // Doesn't count, and doesn't hold it up.
            moment(Did::Follow, "Fay", 0, at(30)),
            moment(Did::Gift, "Bo", 5, at(50)),
            // Too late: a new train.
            moment(Did::Sub, "Cy", 14, at(110)),
        ];
        let run = |n: usize, now| train(&moments[..n], Counts::Subs, wait, at(now));
        assert_eq!(run(0, 0), None);
        assert_eq!(run(1, 59).unwrap().length, 1);
        assert_eq!(run(1, 60), None);
        let grown = run(3, 70).unwrap();
        assert_eq!((grown.length, grown.name.as_str()), (6, "Bo"));
        assert_eq!(grown.until, at(110));
        let new = run(4, 111).unwrap();
        assert_eq!((new.length, new.name.as_str()), (1, "Cy"));

        let of = |counts| train(&moments[..3], counts, wait, at(51)).map(|t| t.length);
        assert_eq!(of(Counts::Follows), Some(1));
        assert_eq!(of(Counts::All), Some(7));
    }

    #[test]
    fn what_a_train_says() {
        let mut style = style();
        let mut train = Train {
            length: 1200,
            name: "{count}".into(),
            until: Instant::now(),
        };
        // A name is never read as a placeholder.
        assert_eq!(text(&style, &train), "Sub train: 1,200 · {count}");
        style.text = "{Name} is number {count}!".into();
        train.name.clear();
        assert_eq!(text(&style, &train), "Anonymous is number 1,200!");
        for counts in Counts::ALL {
            assert_eq!(Counts::from_id(counts.id()), counts);
            assert!(counts.wording().contains("{count}"));
            assert!(counts.wording().contains("{name}"));
        }
    }

    #[test]
    fn the_picture_stays_as_big_and_the_bar_runs_down() {
        if crate::draw::fonts().first().is_none() {
            return;
        }
        let mut pen = Pen::default();
        let style = style();
        let train = |length| Train {
            length,
            name: "Ada".into(),
            until: Instant::now(),
        };
        let none = draw(&mut pen, &style, None);
        assert!(none.rgba.iter().all(|b| *b == 0));
        let full = draw(&mut pen, &style, Some(&(train(3), 1.0)));
        let half = draw(&mut pen, &style, Some(&(train(3), 0.5)));
        assert_eq!((none.width, none.height), (400, full.height));
        assert_eq!(full.height, half.height);
        // The middle of the bar: 28 + 30 + 4 + 2 from the top.
        let red = |frame: &Frame, x: usize| frame.rgba[(64 * 400 + x) * 4];
        assert_eq!(red(&full, 300), 0x7C);
        assert_ne!(red(&half, 300), 0x7C);
        assert_eq!(red(&half, 100), 0x7C);
        // More wagons than there is room for.
        assert_eq!(fitting(386.0, 30.0), 7);
        assert_eq!(fitting(10.0, 30.0), 0);
        let long = draw(&mut pen, &style, Some(&(train(500), 1.0)));
        assert_eq!(long.height, full.height);
    }
}
