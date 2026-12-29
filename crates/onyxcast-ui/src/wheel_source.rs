//! The spin wheel (`docs/concept.md` §5.50): a source type ("Spin Wheel" in
//! the Add list) with fields of the user's own. A button, a hotkey, a
//! channel point reward or support spins it; chance alone says where it
//! stops. Every one has a thread that draws while it turns, and sleeps
//! otherwise.

use std::collections::VecDeque;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use onyxcast_core::{
    Frame, FrameSink, FrameSource, FrameSourceType, MAX_VALUE, Setting, SettingsView, WHEEL_SOURCE,
    clean_alert_text, fill_placeholders,
};
use onyxcast_i18n::tr;
use onyxcast_services::{Activity, ActivityKind};

use crate::draw::{Canvas, rgba};
use crate::look::{Look, Pen, Shared, ink};

/// The longest sleep; a change wakes the thread before.
const SLEEP: Duration = Duration::from_secs(3600);
/// Between two pictures while it turns.
const STEP: Duration = Duration::from_millis(16);
/// How long the result stays, and how long at least if somebody waits.
const RESULT: Duration = Duration::from_secs(10);
const REST: Duration = Duration::from_secs(4);
/// The most fields, and the most who wait for their turn.
const FIELDS: usize = 40;
const QUEUE: usize = 20;
/// The colours of the fields, 0xRRGGBB.
const COLORS: [u32; 8] = [
    0xE5484D, 0xF2994A, 0xE0B020, 0x46A758, 0x12A594, 0x3E63DD, 0x8E4EC6, 0xD6409F,
];

// --- The wheels --------------------------------------------------------------------

/// Every wheel there is, for the hotkey and for what viewers do.
#[derive(Default)]
pub(crate) struct Wheels(Mutex<Vec<Weak<Shared<State>>>>);

impl Wheels {
    fn add(&self, wheel: &Arc<Shared<State>>) {
        if let Ok(mut all) = self.0.lock() {
            all.retain(|w| w.strong_count() > 0);
            all.push(Arc::downgrade(wheel));
        }
    }

    /// Spins the wheels on the program or, if there is none, the first one;
    /// says whether there is one.
    pub(crate) fn spin(&self) -> bool {
        self.queue(
            &Spin {
                who: String::new(),
                by_hand: true,
            },
            |_| true,
        )
    }

    /// A viewer did something. YouTube's and Kick's stay out of the picture
    /// (§5.7).
    pub(crate) fn activity(&self, activity: &Activity) {
        if activity.service.is_foreign() {
            return;
        }
        let spin = Spin {
            who: activity.user.clone().unwrap_or_default(),
            by_hand: false,
        };
        self.queue(&spin, |style| style.triggers.fires(&activity.kind));
    }

    /// Queues `spin` where `wanted`: at the wheels on the program or, if
    /// none is there, at one only, where it waits. Otherwise the same spin
    /// would come once more in every scene.
    fn queue(&self, spin: &Spin, wanted: impl Fn(&Style) -> bool) -> bool {
        let Ok(all) = self.0.lock() else {
            return false;
        };
        let all: Vec<_> = (all.iter().filter_map(Weak::upgrade))
            .filter_map(|wheel| {
                let (_, (wanted, live)) =
                    wheel.read(|s| (s.style.as_ref().is_some_and(&wanted), s.live))?;
                wanted.then_some((wheel, live))
            })
            .collect();
        let any_live = all.iter().any(|(_, live)| *live);
        for (wheel, _) in (all.iter())
            .filter(|(_, live)| *live || !any_live)
            .take(if any_live { all.len() } else { 1 })
        {
            wheel.change(|state| {
                if state.queue.len() < QUEUE {
                    state.queue.push_back(spin.clone());
                }
            });
        }
        !all.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Spin {
    /// Empty: the streamer, or anonymous.
    who: String,
    /// Doesn't wait until the wheel is on the program.
    by_hand: bool,
}

/// What spins a wheel by itself; 0 and an empty title: nothing.
#[derive(Debug, Clone, Default, PartialEq)]
struct Triggers {
    reward: String,
    gifts: u32,
    bits: u32,
    tip: u32,
}

impl Triggers {
    fn fires(&self, kind: &ActivityKind) -> bool {
        match kind {
            ActivityKind::Redemption { reward, .. } => {
                !self.reward.is_empty()
                    && reward.trim().to_lowercase() == self.reward.trim().to_lowercase()
            }
            ActivityKind::GiftSubs { count, .. } => self.gifts > 0 && *count >= self.gifts,
            ActivityKind::Cheer { bits } => self.bits > 0 && *bits >= self.bits,
            ActivityKind::Tip { value, .. } => self.tip > 0 && *value >= f64::from(self.tip),
            _ => false,
        }
    }
}

// --- The source --------------------------------------------------------------------

/// The wheel source type; its instances join `wheels`.
pub(crate) fn source_type(wheels: Arc<Wheels>) -> FrameSourceType {
    let from = |name, label, max, step| Setting::Int {
        name,
        label,
        min: 0,
        max,
        step,
        suffix: "",
        default: 0,
    };
    let mut settings = vec![
        Setting::Button {
            name: "spin",
            label: tr!("Spin"),
        },
        Setting::Text {
            name: "fields",
            label: tr!("Fields, one per line (“*3” at the end: three times as wide)"),
            multiline: true,
            default: tr!("Sing a song\n10 push-ups\nHydrate!\nNo jumping\nTell a joke\nNothing *2"),
        },
        Setting::Int {
            name: "seconds",
            label: tr!("Turns for"),
            min: 2,
            max: 20,
            step: 1,
            suffix: " s",
            default: 6,
        },
        Setting::Text {
            name: "reward",
            label: tr!("Spins with this channel point reward (its title)"),
            multiline: false,
            default: "",
        },
        from(
            "gifts",
            tr!("Spins with so many gifted subs (0: never)"),
            100,
            1,
        ),
        from(
            "bits",
            tr!("Spins with so many bits (0: never)"),
            10_000,
            100,
        ),
        from(
            "tip",
            tr!("Spins with a tip from this amount on (0: never)"),
            500,
            1,
        ),
        Setting::Text {
            name: "result",
            label: tr!("Text for the result, with {result} and {name}"),
            multiline: false,
            default: "",
        },
        Setting::Bool {
            name: "hide",
            label: tr!("Only visible while it turns"),
            default: false,
        },
        Setting::Int {
            name: "size",
            label: tr!("Size"),
            min: 200,
            max: 1600,
            step: 10,
            suffix: " px",
            default: 600,
        },
        Setting::Choice {
            name: "colors",
            label: tr!("Colours"),
            choices: vec![
                ("colorful", tr!("Colourful")),
                ("two", tr!("Two colours in turn")),
            ],
            default: "colorful",
        },
        Setting::Color {
            name: "color_1",
            label: tr!("First colour"),
            default: 0xFFFF_5C7C,
        },
        Setting::Color {
            name: "color_2",
            label: tr!("Second colour"),
            default: 0xFF40_2A24,
        },
    ];
    settings.extend(Look::settings(36, true, None));
    FrameSourceType {
        id: WHEEL_SOURCE,
        name: tr!("Spin Wheel"),
        settings,
        hides: Some(|s, name| matches!(name, "color_1" | "color_2") && s.string("colors") != "two"),
        gpu: false,
        linear: false,
        create: Arc::new(move |sink| -> Box<dyn FrameSource> {
            let shared = Shared::new(State::default());
            wheels.add(&shared);
            let own = shared.clone();
            let _ = std::thread::Builder::new()
                .name("Wheel source".into())
                .spawn(move || draw_loop(&own, &sink));
            Box::new(WheelSource { shared })
        }),
    }
}

#[derive(Default)]
struct State {
    /// `None` until the settings came.
    style: Option<Style>,
    live: bool,
    queue: VecDeque<Spin>,
}

impl State {
    /// Whose turn it is.
    fn next(&mut self) -> Option<Spin> {
        let live = self.live;
        let at = self.queue.iter().position(|s| live || s.by_hand)?;
        self.queue.remove(at)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Style {
    fields: Vec<Field>,
    turns_for: Duration,
    triggers: Triggers,
    /// Empty: Onyxcast's wording.
    result: String,
    hide: bool,
    size: u32,
    /// `None`: colourful.
    colors: Option<[u32; 2]>,
    look: Look,
}

impl Style {
    fn from_settings(s: &SettingsView<'_>) -> Self {
        let number = |name: &str| s.int(name).clamp(0, 1_000_000) as u32;
        let two = s.string("colors") == "two";
        Self {
            fields: fields(&s.string("fields")),
            turns_for: Duration::from_secs(s.int("seconds").clamp(2, 20) as u64),
            triggers: Triggers {
                reward: s.string("reward"),
                gifts: number("gifts"),
                bits: number("bits"),
                tip: number("tip"),
            },
            result: clean_alert_text(&s.string("result"), 100),
            hide: s.bool("hide"),
            size: s.int("size").clamp(200, 1600) as u32,
            colors: two.then(|| ["color_1", "color_2"].map(|c| s.int(c) as u32)),
            look: Look::from_settings(s),
        }
    }

    fn color(&self, i: usize) -> [u8; 3] {
        let last = i + 1 == self.fields.len();
        match self.colors {
            Some(colors) => {
                let [a, b] = colors.map(|c| {
                    let [r, g, b, _] = rgba(c);
                    [r, g, b]
                });
                // An odd number: the last one lies between two of the first
                // colour's neighbours.
                if last && i > 0 && i.is_multiple_of(2) {
                    std::array::from_fn(|c| a[c] / 2 + b[c] / 2)
                } else {
                    [a, b][i % 2]
                }
            }
            None => {
                // Not the first one's colour beside it.
                let at = if last && i > 0 && i.is_multiple_of(COLORS.len()) {
                    COLORS.len() / 2
                } else {
                    i % COLORS.len()
                };
                let [_, r, g, b] = COLORS[at].to_be_bytes();
                [r, g, b]
            }
        }
    }
}

/// A field, and the part of the wheel it takes: 0 to 1, clockwise.
#[derive(Debug, Clone, PartialEq)]
struct Field {
    text: String,
    start: f32,
    end: f32,
}

/// The fields as typed, one per line; `*3` at the end makes one wider.
fn fields(typed: &str) -> Vec<Field> {
    let lines: Vec<(String, u32)> = (typed.lines())
        .filter_map(|line| {
            let line = clean_alert_text(line, 60);
            let weight = |(text, n): (&str, &str)| {
                let n: u32 = n.trim().parse().ok()?;
                (1..=100).contains(&n).then(|| (text.trim().to_owned(), n))
            };
            let (text, n) = (line.rsplit_once('*').and_then(weight))
                .unwrap_or_else(|| (line.trim().to_owned(), 1));
            (!text.is_empty()).then_some((text, n))
        })
        .take(FIELDS)
        .collect();
    let all = lines.iter().map(|(_, n)| n).sum::<u32>().max(1) as f32;
    let mut sum = 0;
    (lines.into_iter())
        .map(|(text, n)| {
            let start = sum as f32 / all;
            sum += n;
            Field {
                text,
                start,
                end: sum as f32 / all,
            }
        })
        .collect()
}

struct WheelSource {
    shared: Arc<Shared<State>>,
}

impl FrameSource for WheelSource {
    fn update(&mut self, settings: &SettingsView<'_>) {
        let style = Style::from_settings(settings);
        self.shared.change(|state| state.style = Some(style));
    }

    fn live(&mut self, live: bool) {
        self.shared.change(|state| state.live = live);
    }

    fn press(&mut self, name: &str) {
        if name == "spin" {
            self.shared.change(|state| {
                if state.queue.len() < QUEUE {
                    state.queue.push_back(Spin {
                        who: String::new(),
                        by_hand: true,
                    });
                }
            });
        }
    }
}

impl Drop for WheelSource {
    fn drop(&mut self) {
        self.shared.close();
    }
}

// --- Turning -----------------------------------------------------------------------

/// A number nobody can foretell: the system's own random keys are in every
/// [`RandomState`].
pub(crate) fn random() -> u64 {
    RandomState::new().hash_one(Instant::now())
}

/// The same from 0 to under 1.
pub(crate) fn chance() -> f32 {
    (random() >> 40) as f32 / (1u64 << 24) as f32
}

/// A wheel on its way to where it stops.
#[derive(Debug, Clone, PartialEq)]
struct Run {
    start: Instant,
    /// In whole turns, clockwise.
    from: f32,
    to: f32,
    lasts: Duration,
    field: usize,
    who: String,
}

impl Run {
    /// `chance` (0 to 1) says which place of the wheel comes to the
    /// pointer: a field twice as wide wins twice as often.
    fn new(style: &Style, who: String, from: f32, chance: f32, start: Instant) -> Option<Self> {
        let field = (style.fields.iter())
            .position(|f| chance < f.end)
            .or_else(|| style.fields.len().checked_sub(1))?;
        let Field {
            start: a, end: b, ..
        } = style.fields[field];
        // Never on the line between two.
        let edge = (b - a) * 0.08;
        let place = chance.clamp(a + edge, b - edge);
        // The pointer is on the right, at 0; more turns the longer it runs.
        let turns = (style.turns_for.as_secs_f32() * 0.9).round().max(3.0);
        let to = from.floor() + turns + 1.0 - place;
        Some(Self {
            start,
            from,
            to,
            lasts: style.turns_for,
            field,
            who,
        })
    }

    /// Where it is, faster at first; `None` once it stands.
    fn at(&self, now: Instant) -> Option<f32> {
        let t = (now - self.start).div_duration_f32(self.lasts);
        (t < 1.0).then(|| self.from + (self.to - self.from) * (1.0 - (1.0 - t).powi(4)))
    }
}

/// The field at the pointer when the wheel is turned that far.
#[cfg(test)]
fn field_at(fields: &[Field], turned: f32) -> Option<usize> {
    let place = (1.0 - turned.rem_euclid(1.0)).rem_euclid(1.0);
    fields.iter().position(|f| place < f.end)
}

/// A source's drawing thread; ends when the source is destroyed.
fn draw_loop(shared: &Shared<State>, sink: &FrameSink) {
    let mut pen = Pen::default();
    let mut style: Option<Style> = None;
    let mut wheel: Option<Canvas> = None;
    let mut turned = 0.0;
    let mut run: Option<Run> = None;
    // What it said last, and since when.
    let mut result: Option<(String, Instant)> = None;
    let mut last: Option<Frame> = None;
    loop {
        let now = Instant::now();
        let rests = (result.as_ref()).is_some_and(|(_, since)| now - *since < REST);
        if run.is_none() && !rests && style.is_some() {
            let mut next = None;
            shared.change(|state| next = state.next());
            if let (Some(spin), Some(style)) = (next, &style) {
                run = Run::new(style, spin.who, turned, chance(), now);
                result = None;
            }
        }
        let Some((version, (new, waiting))) = shared.read(|s| {
            let waiting = s.queue.iter().any(|spin| s.live || spin.by_hand);
            (s.style.clone(), waiting)
        }) else {
            return;
        };
        if new != style {
            if new.as_ref().map(|s| &s.fields) != style.as_ref().map(|s| &s.fields) {
                (run, result) = (None, None);
            }
            style = new;
            wheel = None;
        }
        let mut sleep = SLEEP;
        if let Some(style) = &style {
            pen.take(&style.look);
            if let Some(going) = &run {
                match going.at(now) {
                    Some(at) => turned = at,
                    None => {
                        turned = going.to.rem_euclid(1.0);
                        let field = &style.fields[going.field].text;
                        result = Some((says(style, field, &going.who), now));
                        run = None;
                    }
                }
            }
            if let Some((_, since)) = &result {
                let left = RESULT.saturating_sub(now - *since);
                if left.is_zero() {
                    result = None;
                } else {
                    sleep = left;
                }
            }
            if run.is_some() {
                sleep = STEP;
            } else if waiting {
                let since = result.as_ref().map_or(REST, |(_, since)| now - *since);
                sleep = (REST.saturating_sub(since)).max(Duration::from_millis(1));
            }
            let wheel = wheel.get_or_insert_with(|| paint(&mut pen, style));
            let shown = !style.hide || run.is_some() || result.is_some();
            let text = result.as_ref().map(|(text, _)| text.as_str());
            let frame = draw(&mut pen, style, shown.then_some((&*wheel, turned)), text);
            if last.as_ref() != Some(&frame) {
                sink.show(frame.clone());
                last = Some(frame);
            }
        }
        shared.wait(version, sleep);
    }
}

/// What it says when it stands.
fn says(style: &Style, field: &str, who: &str) -> String {
    let own = Some(style.result.as_str()).filter(|t| !t.is_empty());
    let wording = match own {
        Some(own) => own,
        None if who.is_empty() => "{result}",
        None => "{name}: {result}",
    };
    fill_placeholders(wording, MAX_VALUE, |placeholder| match placeholder {
        "result" => Some(field.to_owned()),
        "name" => Some(who.to_owned()),
        _ => None,
    })
}

// --- Drawing -----------------------------------------------------------------------

/// The wheel as it stands at the start: the first field begins at the
/// pointer on the right and goes down.
fn paint(pen: &mut Pen, style: &Style) -> Canvas {
    let size = style.size as f32;
    let radius = size / 2.0 - 1.0;
    let rim = (radius * 0.035).max(3.0);
    let look = &style.look;
    let mut wheel = Canvas::new(style.size, style.size, [0; 4]);
    if style.fields.is_empty() {
        return wheel;
    }
    // Each field's text, as it lies on its middle line from the rim inwards.
    let (outer, inner) = (radius - rim * 2.2, radius * 0.24);
    let labels: Vec<(Canvas, f32, f32)> = (style.fields.iter())
        .map(|f| {
            let span = (f.end - f.start).min(0.5);
            let high = std::f32::consts::TAU * span * radius * 0.55;
            let mut px = look.px.min(high * 0.75).max(8.0);
            // Smaller rather than cut off, as far as it can still be read.
            let wide = pen.width(&f.text, look.bold, px);
            if wide > outer - inner {
                px = (px * (outer - inner) / wide * 0.98).max(px * 0.5).max(8.0);
            }
            let text = pen.fit(&f.text, look.bold, px, outer - inner);
            let long = pen.width(&text, look.bold, px).ceil().max(1.0) + 4.0;
            let mut label = Canvas::new(long as u32, (px * 1.4).ceil() as u32, [0; 4]);
            let high = label.height as f32;
            pen.line(
                &mut label,
                &text,
                ink(look, px, look.text),
                (0.0, 0.0, high),
            );
            (label, outer - long, (f.start + f.end) / 2.0)
        })
        .collect();
    let light = |c: [u8; 3]| c.map(f32::from);
    for y in 0..style.size {
        for x in 0..style.size {
            let (dx, dy) = (x as f32 + 0.5 - size / 2.0, y as f32 + 0.5 - size / 2.0);
            let far = dx.hypot(dy);
            let cover = (radius - far + 0.5).clamp(0.0, 1.0);
            if cover <= 0.0 {
                continue;
            }
            let (px, py) = (x as i32, y as i32);
            let place = (dy.atan2(dx) / std::f32::consts::TAU).rem_euclid(1.0);
            let i = (style.fields.iter())
                .position(|f| place < f.end)
                .unwrap_or(style.fields.len() - 1);
            wheel.blend(px, py, light(style.color(i)), cover);
            // A thin line where a field begins and ends.
            if style.fields.len() > 1 {
                let Field { start, end, .. } = style.fields[i];
                let gap = (place - start).min(end - place) * std::f32::consts::TAU * far;
                wheel.blend(px, py, [0.0; 3], (1.2 - gap).clamp(0.0, 1.0) * 0.45);
            }
            let (label, from, middle) = &labels[i];
            let (sin, cos) = (middle * std::f32::consts::TAU).sin_cos();
            let along = dx * cos + dy * sin - from;
            let across = dy * cos - dx * sin + label.height as f32 / 2.0;
            let [r, g, b, a] = label.sample(along, across);
            wheel.blend(px, py, [r, g, b], a);
            let ring = (far - (radius - rim) + 0.5).clamp(0.0, 1.0);
            wheel.blend(px, py, [24.0, 24.0, 32.0], ring * cover);
        }
    }
    wheel
}

/// The wheel turned, the pointer on its right and the result below. Not
/// `shown`: empty, but as big.
fn draw(pen: &mut Pen, style: &Style, shown: Option<(&Canvas, f32)>, text: Option<&str>) -> Frame {
    let look = &style.look;
    let size = style.size as f32;
    let beak = (size * 0.07).round();
    let band = (look.px * 1.8).round();
    let mut canvas = Canvas::new(style.size + beak as u32, style.size + band as u32, [0; 4]);
    let Some((wheel, turned)) = shown.filter(|_| !style.fields.is_empty()) else {
        return canvas.into_frame();
    };
    canvas.turned(wheel, turned);
    let middle = size / 2.0;
    let hub = size * 0.11;
    let round = |canvas: &mut Canvas, r: f32, color: [u8; 3]| {
        canvas.rounded((middle - r, middle - r, 2.0 * r, 2.0 * r), r, color, 1.0);
    };
    round(&mut canvas, hub, [24, 24, 32]);
    round(&mut canvas, hub * 0.72, [235, 235, 245]);
    // The pointer: a wedge whose tip lies on the rim.
    let tip = size - beak * 0.9;
    let long = beak * 1.8;
    for y in (middle - long / 2.0) as i32..=(middle + long / 2.0) as i32 {
        for x in tip as i32..canvas.width as i32 {
            let (fx, fy) = (x as f32 + 0.5 - tip, (y as f32 + 0.5 - middle).abs());
            let inside = fx * 0.42 - fy;
            canvas.blend(x, y, [24.0, 24.0, 32.0], (inside + 0.5).clamp(0.0, 1.0));
            canvas.blend(x, y, [255.0; 3], (inside - beak * 0.12).clamp(0.0, 1.0));
        }
    }
    if let Some(text) = text {
        let side = (look.px * 0.5).round();
        let text = pen.fit(text, look.bold, look.px, size - 2.0 * side);
        let wide = pen.width(&text, look.bold, look.px) + 2.0 * side;
        let (x, top) = (((size - wide) / 2.0).round(), size + look.px * 0.2);
        let high = (look.px * 1.5).round();
        // Always on something dark or of the user's own: it must be read.
        let [r, g, b, a] = rgba(look.background);
        let (color, alpha) = if a > 0 {
            ([r, g, b], f32::from(a) / 255.0)
        } else {
            ([24, 24, 32], 0.85)
        };
        canvas.rounded((x, top, wide, high), high * 0.3, color, alpha);
        let words = ink(look, look.px, look.text);
        pen.line(&mut canvas, &text, words, (x + side, top, high));
    }
    canvas.into_frame()
}

#[cfg(test)]
mod tests {
    use onyxcast_services::Service;

    use super::*;

    fn style() -> Style {
        Style {
            fields: fields("A\nB *2\n\n  C*x \nD*0\n*4"),
            turns_for: Duration::from_secs(6),
            triggers: Triggers {
                reward: "Spin the Wheel".into(),
                gifts: 5,
                bits: 0,
                tip: 10,
            },
            result: String::new(),
            hide: false,
            size: 200,
            colors: None,
            look: Look::plain(16.0),
        }
    }

    #[test]
    fn fields_are_as_wide_as_they_should() {
        let fields = style().fields;
        let texts: Vec<&str> = fields.iter().map(|f| f.text.as_str()).collect();
        // What isn't a number, or none that makes sense, belongs to the text.
        assert_eq!(texts, ["A", "B", "C*x", "D*0"]);
        assert_eq!((fields[1].start, fields[1].end), (0.2, 0.6));
        assert_eq!(fields[3].end, 1.0);
        assert!(super::fields(" \n").is_empty());
        assert_eq!(super::fields(&"x\n".repeat(99)).len(), FIELDS);
    }

    #[test]
    fn it_stops_where_chance_wants() {
        let style = style();
        let start = Instant::now();
        let mut hits = [0; 4];
        for i in 0..1000 {
            let run = Run::new(&style, String::new(), 0.3, i as f32 / 1000.0, start).unwrap();
            assert_eq!(field_at(&style.fields, run.to), Some(run.field));
            assert!(run.to - run.from > 4.0);
            hits[run.field] += 1;
        }
        assert_eq!(hits, [200, 400, 200, 200]);
        let run = Run::new(&style, String::new(), 0.3, 0.999, start).unwrap();
        assert_eq!(run.at(start), Some(0.3));
        let soon = run.at(start + Duration::from_secs(3)).unwrap();
        assert!(soon > (run.from + run.to) / 2.0 && soon < run.to);
        assert_eq!(run.at(start + Duration::from_secs(6)), None);
        let empty = Style {
            fields: Vec::new(),
            ..style
        };
        assert_eq!(Run::new(&empty, String::new(), 0.0, 0.5, start), None);
        assert!((0..100).map(|_| chance()).all(|c| (0.0..1.0).contains(&c)));
        assert_ne!((chance(), chance()), (chance(), chance()));
    }

    fn activity(service: Service, kind: ActivityKind) -> Activity {
        Activity {
            service,
            user: Some("Ada".into()),
            message: String::new(),
            channel: None,
            at: std::time::SystemTime::UNIX_EPOCH,
            kind,
        }
    }

    #[test]
    fn who_may_spin_it() {
        let wheels = Wheels::default();
        assert!(!wheels.spin());
        let new = |live| {
            let wheel = Shared::new(State {
                style: Some(style()),
                live,
                queue: VecDeque::new(),
            });
            wheels.add(&wheel);
            wheel
        };
        let (a, b) = (new(false), new(false));
        let waiting = |wheel: &Shared<State>| wheel.read(|s| s.queue.len()).unwrap().1;
        let gift = |count| ActivityKind::GiftSubs { tier: 1, count };
        wheels.activity(&activity(Service::Twitch, gift(4)));
        wheels.activity(&activity(
            Service::Twitch,
            ActivityKind::Cheer { bits: 9999 },
        ));
        wheels.activity(&activity(Service::Kick, gift(5)));
        assert_eq!((waiting(&a), waiting(&b)), (0, 0));
        // Neither is on the program: it waits at one of them.
        wheels.activity(&activity(Service::Twitch, gift(5)));
        assert_eq!((waiting(&a), waiting(&b)), (1, 0));
        a.change(|s| assert_eq!(s.next(), None));
        // The one on the program takes the others.
        b.change(|s| s.live = true);
        let reward = ActivityKind::Redemption {
            id: "1".into(),
            reward_id: "2".into(),
            reward: "spin the wheel ".into(),
            cost: 100,
        };
        wheels.activity(&activity(Service::Twitch, reward));
        assert!(wheels.spin());
        assert_eq!((waiting(&a), waiting(&b)), (1, 2));
        b.change(|s| assert_eq!(s.next().unwrap().who, "Ada"));
        // By hand it turns off the program, too, before those who wait.
        a.change(|s| {
            s.queue.push_back(Spin {
                who: String::new(),
                by_hand: true,
            });
            assert!(s.next().unwrap().by_hand);
            s.live = true;
            assert_eq!(s.next().unwrap().who, "Ada");
        });
    }

    #[test]
    fn what_it_says() {
        let mut style = style();
        assert_eq!(says(&style, "{name}", "Ada"), "Ada: {name}");
        assert_eq!(says(&style, "Sing", ""), "Sing");
        style.result = "{Result} for {name}!".into();
        assert_eq!(says(&style, "Sing", "Bo"), "Sing for Bo!");
    }

    #[test]
    fn neighbours_have_different_colours() {
        for two in [None, Some([0xFF00_00FF, 0xFF00_FF00])] {
            for n in 2..30 {
                let style = Style {
                    fields: fields(&"x\n".repeat(n)),
                    colors: two,
                    ..style()
                };
                for i in 0..n {
                    assert_ne!(style.color(i), style.color((i + 1) % n), "{n} {i}");
                }
            }
        }
    }

    #[test]
    fn the_picture_turns() {
        if crate::draw::fonts().first().is_none() {
            return;
        }
        let mut pen = Pen::default();
        let style = Style {
            fields: fields("a\nb"),
            colors: Some([0xFF00_00FF, 0xFF00_FF00]),
            ..style()
        };
        let wheel = paint(&mut pen, &style);
        let at = |frame: &Frame, x: u32, y: u32| {
            let i = ((y * frame.width + x) * 4) as usize;
            [frame.rgba[i], frame.rgba[i + 1], frame.rgba[i + 2]]
        };
        // The first field is the lower half, until it is turned round.
        let (above, below) = ((60, 30), (60, 170));
        let still = draw(&mut pen, &style, Some((&wheel, 0.0)), None);
        assert_eq!(at(&still, below.0, below.1), [255, 0, 0]);
        assert_eq!(at(&still, above.0, above.1), [0, 255, 0]);
        let half = draw(&mut pen, &style, Some((&wheel, 7.5)), Some("a"));
        assert_eq!(at(&half, below.0, below.1), [0, 255, 0]);
        assert_eq!(at(&half, above.0, above.1), [255, 0, 0]);
        let none = draw(&mut pen, &style, None, None);
        assert_eq!((none.width, none.height), (half.width, half.height));
        assert!(none.rgba.iter().all(|b| *b == 0));
    }
}
