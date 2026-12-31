//! The jar (`docs/concept.md` §5.51): a source type ("The Jar" in the Add
//! list) that a heart falls into for a follower, a star for a sub, and so
//! on. They pile up and roll over the rim once it is full. Every one has a
//! thread that draws while something moves, and sleeps otherwise.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use onyxcast_core::{
    Frame, FrameSink, FrameSource, FrameSourceType, JAR_SOURCE, Setting, SettingsView,
};
use onyxcast_i18n::tr;
use onyxcast_services::decode_image_sized;

use crate::draw::{Canvas, rgba};
use crate::names::{Did, Moment, NamesFeed};
use crate::pngtuber::IMAGE_FILTER;
use crate::wheel_source::chance;

/// The longest sleep; the feed wakes the thread before.
const SLEEP: Duration = Duration::from_secs(3600);
/// Between two pictures while something moves.
const STEP: Duration = Duration::from_millis(16);
/// How long the things of the example stay.
const SAMPLE: Duration = Duration::from_secs(15);
/// The most things there are at once, and the most that wait to fall.
const MOST: usize = 400;
/// The most things one event brings.
const PER_EVENT: u32 = 100;

// --- What falls --------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Heart,
    Star,
    Gift,
    /// In the colour Twitch gives so many bits.
    Gem([u8; 3]),
    Coin,
    Face,
}

impl Kind {
    /// How big it is beside the others.
    fn size(self) -> f32 {
        match self {
            Self::Heart | Self::Gift => 1.0,
            Self::Star => 1.1,
            Self::Gem(_) => 0.8,
            Self::Coin => 1.2,
            Self::Face => 0.9,
        }
    }
}

/// What this brings: how many of what.
fn things(moment: &Moment) -> (Kind, u32) {
    let count = moment.count;
    let (kind, n) = match moment.did {
        Did::Follow => (Kind::Heart, 1),
        Did::Sub => (Kind::Star, 1),
        Did::Gift => (Kind::Gift, count),
        Did::Cheer => {
            let color = match count {
                0..100 => [0x97, 0x97, 0x97],
                100..1000 => [0x9C, 0x3E, 0xE8],
                1000..5000 => [0x1D, 0xB2, 0xA5],
                5000..10_000 => [0x00, 0x99, 0xFE],
                _ => [0xF4, 0x30, 0x21],
            };
            (Kind::Gem(color), (count / 100).min(30))
        }
        Did::Tip => (Kind::Coin, 1),
        Did::Raid => (Kind::Face, count.min(50)),
    };
    (kind, n.clamp(1, PER_EVENT))
}

// --- The source --------------------------------------------------------------------

/// The jar source type, fed by `feed`.
pub(crate) fn source_type(feed: Arc<NamesFeed>) -> FrameSourceType {
    let falls = |name, label| Setting::Bool {
        name,
        label,
        default: true,
    };
    let settings = vec![
        falls("follows", tr!("New followers: hearts")),
        falls(
            "subs",
            tr!("Subs: stars, and a present for each gifted one"),
        ),
        falls("bits", tr!("Bits: a gem for every 100")),
        falls("tips", tr!("Tips: coins")),
        falls("raids", tr!("Raids: a face for every viewer")),
        Setting::Path {
            name: "picture",
            label: tr!("Own picture instead (optional)"),
            filter: IMAGE_FILTER,
        },
        Setting::Choice {
            name: "things",
            label: tr!("Size of the things"),
            choices: vec![
                ("small", tr!("Small")),
                ("medium", tr!("Medium")),
                ("large", tr!("Large")),
            ],
            default: "medium",
        },
        Setting::Int {
            name: "size",
            label: tr!("Height"),
            min: 200,
            max: 1600,
            step: 10,
            suffix: " px",
            default: 700,
        },
        Setting::Color {
            name: "glass",
            label: tr!("Colour of the glass"),
            default: 0xFFFF_FFFF,
        },
        Setting::Button {
            name: "sample",
            label: tr!("Show an example"),
        },
        Setting::Button {
            name: "empty",
            label: tr!("Empty the jar"),
        },
    ];
    FrameSourceType {
        id: JAR_SOURCE,
        name: tr!("The Jar"),
        settings,
        hides: None,
        gpu: false,
        linear: false,
        create: Arc::new(move |sink| -> Box<dyn FrameSource> {
            let (orders, inbox) = mpsc::channel();
            let source = JarSource {
                feed: feed.clone(),
                orders: Some(orders),
            };
            let feed = feed.clone();
            let _ = std::thread::Builder::new()
                .name("Jar source".into())
                .spawn(move || draw_loop(&feed, &inbox, &sink));
            Box::new(source)
        }),
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Style {
    follows: bool,
    subs: bool,
    bits: bool,
    tips: bool,
    raids: bool,
    /// Empty: Onyxcast's own.
    picture: PathBuf,
    /// Of a thing of size 1, as a part of the height.
    radius: f32,
    height: u32,
    /// 0xAABBGGRR, like OBS.
    glass: u32,
}

impl Style {
    fn from_settings(s: &SettingsView<'_>) -> Self {
        Self {
            follows: s.bool("follows"),
            subs: s.bool("subs"),
            bits: s.bool("bits"),
            tips: s.bool("tips"),
            raids: s.bool("raids"),
            picture: PathBuf::from(s.string("picture").trim()),
            radius: match s.string("things").as_str() {
                "small" => 0.023,
                "large" => 0.050,
                _ => 0.034,
            },
            height: s.int("size").clamp(200, 1600) as u32,
            glass: s.int("glass") as u32,
        }
    }

    fn wants(&self, did: Did) -> bool {
        match did {
            Did::Follow => self.follows,
            Did::Sub | Did::Gift => self.subs,
            Did::Cheer => self.bits,
            Did::Tip => self.tips,
            Did::Raid => self.raids,
        }
    }
}

enum Order {
    Style(Style),
    Sample,
    Empty,
}

struct JarSource {
    feed: Arc<NamesFeed>,
    /// `Some` until it is dropped.
    orders: Option<Sender<Order>>,
}

impl JarSource {
    fn send(&self, order: Order) {
        if let Some(orders) = &self.orders {
            let _ = orders.send(order);
        }
        self.feed.touch();
    }
}

impl FrameSource for JarSource {
    fn update(&mut self, settings: &SettingsView<'_>) {
        self.send(Order::Style(Style::from_settings(settings)));
    }

    fn press(&mut self, name: &str) {
        match name {
            "sample" => self.send(Order::Sample),
            "empty" => self.send(Order::Empty),
            _ => {}
        }
    }
}

impl Drop for JarSource {
    fn drop(&mut self) {
        // The thread sees that it is over once it wakes.
        self.orders = None;
        self.feed.touch();
    }
}

/// What waits to fall into the jar.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Waiting {
    kind: Kind,
    sample: bool,
}

/// What is in the jar and on its way there.
#[derive(Default)]
struct Jar {
    world: World,
    queue: VecDeque<Waiting>,
    /// When the next one may fall.
    next: Option<Instant>,
    /// Everything until then is in it, or was.
    seen: Option<Instant>,
    /// When the things of the example go.
    sample_until: Option<Instant>,
}

impl Jar {
    fn empty(&mut self) {
        self.world.things.clear();
        self.queue.clear();
        self.sample_until = None;
    }

    /// Queues what happened since the last time.
    fn take(&mut self, moments: &[Moment], style: &Style) {
        for moment in moments {
            if self.seen.is_some_and(|seen| moment.at <= seen) {
                continue;
            }
            self.seen = Some(moment.at);
            if !style.wants(moment.did) {
                continue;
            }
            let (kind, n) = things(moment);
            let waiting = Waiting {
                kind,
                sample: false,
            };
            self.queue.extend((0..n).map(|_| waiting));
        }
        let over = self.queue.len().saturating_sub(MOST);
        self.queue.drain(..over);
    }

    fn sample(&mut self, now: Instant) {
        let gem = Kind::Gem([0x9C, 0x3E, 0xE8]);
        let kinds = [
            Kind::Heart,
            Kind::Star,
            Kind::Gift,
            gem,
            Kind::Coin,
            Kind::Face,
        ];
        self.queue.retain(|w| !w.sample);
        self.queue.extend(
            kinds
                .iter()
                .cycle()
                .take(18)
                .map(|&kind| Waiting { kind, sample: true }),
        );
        self.sample_until = Some(now + SAMPLE);
    }

    /// Moves everything on to `now`, `passed` after the last time.
    fn go(&mut self, now: Instant, passed: Duration, radius: f32) {
        if self.sample_until.is_some_and(|until| now >= until) {
            self.sample_until = None;
            self.queue.retain(|w| !w.sample);
            self.world.things.retain(|t| !t.sample);
            self.world.wake();
        }
        if self.next.is_none_or(|next| now >= next)
            && let Some(new) = self.queue.pop_front()
        {
            // A big raid doesn't take half a minute.
            let pause = if self.queue.len() > 60 { 40 } else { 90 };
            self.next = Some(now + Duration::from_millis(pause));
            self.world.drop_in(new, radius);
        }
        self.world.go(passed);
    }

    fn moves(&self) -> bool {
        !self.queue.is_empty() || !self.world.rests()
    }
}

/// A source's drawing thread; ends when the source is destroyed.
fn draw_loop(feed: &NamesFeed, inbox: &Receiver<Order>, sink: &FrameSink) {
    let mut style: Option<Style> = None;
    let mut jar = Jar::default();
    let mut pictures: Option<Pictures> = None;
    let mut began: Option<Instant> = None;
    let mut before = Instant::now();
    let mut last: Option<Frame> = None;
    loop {
        // Before the orders: a change after this ends the wait below.
        let (version, live, moments) = feed.moments();
        let now = Instant::now();
        // Every stream starts with an empty one.
        let stream = feed.began();
        if stream != began {
            began = stream;
            jar.empty();
            jar.seen = jar.seen.max(stream);
        }
        loop {
            match inbox.try_recv() {
                Ok(Order::Style(new)) if style.as_ref() == Some(&new) => {}
                Ok(Order::Style(new)) => {
                    if style.is_none() && !live && moments.is_empty() {
                        jar.sample(now);
                    }
                    jar.world.resize(new.radius);
                    pictures = None;
                    style = Some(new);
                }
                Ok(Order::Sample) => jar.sample(now),
                Ok(Order::Empty) => {
                    jar.empty();
                    jar.seen = Some(now);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        let mut sleep = SLEEP;
        if let Some(style) = &style {
            jar.take(&moments, style);
            jar.go(now, now - before, style.radius);
            let pictures = pictures.get_or_insert_with(|| Pictures::new(style));
            let frame = draw(pictures, style, &jar.world.things);
            if last.as_ref() != Some(&frame) {
                sink.show(frame.clone());
                last = Some(frame);
            }
            sleep = if jar.moves() {
                STEP.saturating_sub(now.elapsed())
                    .max(Duration::from_millis(1))
            } else {
                (jar.sample_until).map_or(SLEEP, |until| until.saturating_duration_since(now))
            };
        }
        before = now;
        feed.wait(version, sleep);
    }
}

// --- Falling -----------------------------------------------------------------------
//
// Everything is measured in heights of the picture, so another size changes
// nothing but the picture.

/// The picture's width, and the jar's middle.
const WIDE: f32 = 0.84;
const MIDDLE: f32 = WIDE / 2.0;
/// Half as wide as the opening and the belly.
const NECK: f32 = 0.235;
const BELLY: f32 = 0.31;
/// Where the rim is, where the shoulder begins and ends, and the bottom.
const RIM: f32 = 0.24;
const SHOULDER: (f32, f32) = (0.28, 0.36);
const BOTTOM: f32 = 0.975;
/// The round corners below.
const CORNER: f32 = 0.09;
/// Half as thick as the glass.
const GLASS: f32 = 0.007;

const GRAVITY: f32 = 2.4;
/// How far everything is moved on at once, and in how many small steps.
const TICK: f32 = 1.0 / 60.0;
const PARTS: usize = 6;
/// How often each push is worked out again, as every one changes others.
const ROUNDS: usize = 2;
/// How much of its speed something keeps when it bounces, and from which
/// speed on it bounces at all.
const BOUNCE: (f32, f32) = (0.3, 0.25);
const FRICTION: f32 = 0.12;
/// Slower than this for so long: everything rests. After [`TIRED`] it does
/// anyway.
const SLOW: f32 = 0.025;
const CALM: f32 = 0.4;
const TIRED: f32 = 10.0;

#[derive(Debug, Clone, PartialEq)]
struct Thing {
    /// Its own for as long as it is there.
    id: u32,
    kind: Kind,
    sample: bool,
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    r: f32,
    /// Clockwise, in radians.
    angle: f32,
    spin: f32,
}

impl Thing {
    /// How easy it is to move: 1 by its mass.
    fn ease(&self) -> f32 {
        1.0 / (self.r * self.r)
    }

    /// Pushes it at its edge: by `along` in the direction `n`, and by
    /// `across` to the side, which also turns it.
    fn push(&mut self, n: (f32, f32), along: f32, across: f32) {
        let ease = self.ease();
        self.vx += (along * n.0 - across * n.1) * ease;
        self.vy += (along * n.1 + across * n.0) * ease;
        self.spin -= 2.0 * across * ease / self.r;
    }
}

/// The jar's outline from the left end of the rim to the right one.
fn outline() -> Vec<(f32, f32)> {
    let mut half = vec![(NECK, RIM), (NECK, SHOULDER.0), (BELLY, SHOULDER.1)];
    for i in 0..=8 {
        let (sin, cos) = (i as f32 / 8.0 * std::f32::consts::FRAC_PI_2).sin_cos();
        half.push((
            BELLY - CORNER + CORNER * cos,
            BOTTOM - CORNER + CORNER * sin,
        ));
    }
    let left = half.iter().map(|&(x, y)| (MIDDLE - x, y));
    let right = half.iter().rev().map(|&(x, y)| (MIDDLE + x, y));
    left.chain(right).collect()
}

/// Half as wide as the jar is at this height; 0 above and below it.
fn half_width(y: f32) -> f32 {
    if !(RIM..=BOTTOM).contains(&y) {
        0.0
    } else if y < SHOULDER.0 {
        NECK
    } else if y < SHOULDER.1 {
        NECK + (BELLY - NECK) * (y - SHOULDER.0) / (SHOULDER.1 - SHOULDER.0)
    } else {
        let down = (y - (BOTTOM - CORNER)).max(0.0);
        BELLY - CORNER + (CORNER * CORNER - down * down).max(0.0).sqrt()
    }
}

/// The point of the line from `a` to `b` that is nearest to `p`.
fn nearest(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let along = ((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy);
    let along = along.clamp(0.0, 1.0);
    (a.0 + dx * along, a.1 + dy * along)
}

struct World {
    things: Vec<Thing>,
    walls: Vec<(f32, f32)>,
    /// Who touches what, or may do so during the next tick.
    contacts: Vec<Contact>,
    next_id: u32,
    /// Time that passed but isn't moved on yet.
    rest: f32,
    /// How long everything has been slow, and moving at all.
    calm: f32,
    awake: f32,
}

impl Default for World {
    fn default() -> Self {
        Self {
            things: Vec::new(),
            walls: outline(),
            contacts: Vec::new(),
            next_id: 0,
            rest: 0.0,
            calm: 0.0,
            awake: 0.0,
        }
    }
}

impl World {
    fn wake(&mut self) {
        (self.calm, self.awake) = (0.0, 0.0);
    }

    fn rests(&self) -> bool {
        self.things.is_empty() || self.calm >= CALM || self.awake >= TIRED
    }

    /// Makes everything so big; `radius` is that of a thing of size 1.
    fn resize(&mut self, radius: f32) {
        for thing in &mut self.things {
            let r = radius * thing.kind.size();
            if thing.r != r {
                thing.r = r;
                (self.calm, self.awake) = (0.0, 0.0);
            }
        }
    }

    /// Lets one fall from above into the opening.
    fn drop_in(&mut self, new: Waiting, radius: f32) {
        if self.things.len() >= MOST {
            self.things.remove(0);
        }
        let r = radius * new.kind.size();
        let room = NECK - GLASS - r - 0.01;
        self.next_id += 1;
        self.things.push(Thing {
            id: self.next_id,
            kind: new.kind,
            sample: new.sample,
            x: MIDDLE + (chance() * 2.0 - 1.0) * room,
            y: -r,
            vx: (chance() - 0.5) * 0.1,
            vy: 0.0,
            r,
            angle: chance() * std::f32::consts::TAU,
            spin: (chance() - 0.5) * 8.0,
        });
        self.wake();
    }

    fn go(&mut self, passed: Duration) {
        if self.rests() {
            self.rest = 0.0;
            return;
        }
        // After a hitch it goes on from where it was.
        self.rest = (self.rest + passed.as_secs_f32()).min(4.0 * TICK);
        while self.rest >= TICK {
            self.rest -= TICK;
            self.tick();
        }
    }

    fn tick(&mut self) {
        self.find_contacts();
        let dt = TICK / PARTS as f32;
        for _ in 0..PARTS {
            for thing in &mut self.things {
                thing.vy += GRAVITY * dt;
            }
            for contact in &mut self.contacts {
                contact.begin(&mut self.things, &self.walls);
            }
            for _ in 0..ROUNDS {
                for contact in &mut self.contacts {
                    contact.solve(&mut self.things);
                }
            }
            for thing in &mut self.things {
                thing.x += thing.vx * dt;
                thing.y += thing.vy * dt;
                thing.angle += thing.spin * dt;
                thing.vx *= 1.0 - 0.4 * dt;
                thing.spin *= 1.0 - 2.0 * dt;
            }
            for contact in &self.contacts {
                contact.part(&mut self.things);
            }
        }
        // What rolled over the rim falls out of the picture.
        self.things
            .retain(|t| t.y < 1.0 + t.r && (-t.r..WIDE + t.r).contains(&t.x));
        let slow = (self.things.iter()).all(|t| t.vx.hypot(t.vy) < SLOW);
        self.calm = if slow { self.calm + TICK } else { 0.0 };
        self.awake += TICK;
    }

    /// Who may touch what during this tick; how hard they pushed each other
    /// in the last one stays known, so a pile carries its own weight.
    fn find_contacts(&mut self) {
        let known: HashMap<_, _> = (self.contacts.iter())
            .filter(|c| c.along > 0.0)
            .map(|c| (c.ids, (c.along, c.across)))
            .collect();
        self.contacts.clear();
        let mut order: Vec<usize> = (0..self.things.len()).collect();
        order.sort_by(|&i, &j| self.things[i].x.total_cmp(&self.things[j].x));
        let mut add = |ids: (u32, u32), thing: usize, other: Other| {
            let (along, across) = known.get(&ids).copied().unwrap_or_default();
            self.contacts.push(Contact {
                ids,
                thing,
                other,
                n: (0.0, 0.0),
                deep: 0.0,
                along,
                across,
                bounce: 0.0,
            });
        };
        for (at, &i) in order.iter().enumerate() {
            let a = &self.things[i];
            for (wall, ends) in self.walls.windows(2).enumerate() {
                let (x, y) = nearest((a.x, a.y), ends[0], ends[1]);
                if (a.x - x).hypot(a.y - y) < a.r + GLASS + 0.05 {
                    // Things count up from 1.
                    add((a.id, 0x8000_0000 + wall as u32), i, Other::Wall(wall));
                }
            }
            for &j in &order[at + 1..] {
                let b = &self.things[j];
                let near = a.r + b.r + 0.05;
                // Further than any two can reach.
                if b.x - a.x > near.max(0.2) {
                    break;
                }
                if (b.x - a.x).hypot(b.y - a.y) < near {
                    let (i, j) = if a.id < b.id { (i, j) } else { (j, i) };
                    let ids = (self.things[i].id, self.things[j].id);
                    add(ids, i, Other::Thing(j));
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Other {
    Thing(usize),
    /// Where it begins in the outline.
    Wall(usize),
}

/// A thing that touches another or the glass, or may soon.
#[derive(Debug)]
struct Contact {
    ids: (u32, u32),
    thing: usize,
    other: Other,
    /// From the other to the thing.
    n: (f32, f32),
    /// How deep they are in each other; not above 0: they don't touch.
    deep: f32,
    /// How hard they push each other: apart, and to the side.
    along: f32,
    across: f32,
    /// How fast they part again.
    bounce: f32,
}

impl Contact {
    /// How fast the thing comes closer, and how fast its edge rubs.
    fn speeds(&self, things: &[Thing]) -> (f32, f32) {
        let a = &things[self.thing];
        let (mut vx, mut vy, mut turn) = (a.vx, a.vy, a.spin * a.r);
        if let Other::Thing(b) = self.other {
            let b = &things[b];
            vx -= b.vx;
            vy -= b.vy;
            turn += b.spin * b.r;
        }
        let (nx, ny) = self.n;
        (-(vx * nx + vy * ny), vy * nx - vx * ny - turn)
    }

    fn push(&self, things: &mut [Thing], along: f32, across: f32) {
        things[self.thing].push(self.n, along, across);
        if let Other::Thing(b) = self.other {
            // From its own side everything is the same.
            things[b].push((-self.n.0, -self.n.1), along, across);
        }
    }

    /// Looks where they are now, and pushes as hard as the last time.
    fn begin(&mut self, things: &mut [Thing], walls: &[(f32, f32)]) {
        let a = &things[self.thing];
        let ((x, y), reach) = match self.other {
            Other::Thing(b) => ((things[b].x, things[b].y), a.r + things[b].r),
            Other::Wall(at) => (nearest((a.x, a.y), walls[at], walls[at + 1]), a.r + GLASS),
        };
        let (dx, dy) = (a.x - x, a.y - y);
        let far = dx.hypot(dy);
        self.deep = reach - far;
        if self.deep <= 0.0 {
            (self.along, self.across) = (0.0, 0.0);
            return;
        }
        // Exactly at the same place: one above the other.
        self.n = if far > 1e-6 {
            (dx / far, dy / far)
        } else {
            (0.0, -1.0)
        };
        let (closing, _) = self.speeds(things);
        self.bounce = if self.along == 0.0 && closing > BOUNCE.1 {
            BOUNCE.0 * closing
        } else {
            0.0
        };
        self.push(things, self.along, self.across);
    }

    /// Pushes until they no longer come closer, and rubs.
    fn solve(&mut self, things: &mut [Thing]) {
        if self.deep <= 0.0 {
            return;
        }
        let ease = things[self.thing].ease()
            + match self.other {
                Other::Thing(b) => things[b].ease(),
                Other::Wall(_) => 0.0,
            };
        let (closing, _) = self.speeds(things);
        let along = (self.along + (closing + self.bounce) / ease).max(0.0);
        self.push(things, along - self.along, 0.0);
        self.along = along;
        // A disc also starts to turn: three times as easy to move at its edge.
        let (_, slide) = self.speeds(things);
        let most = FRICTION * along;
        let across = (self.across - slide / (3.0 * ease)).clamp(-most, most);
        self.push(things, 0.0, across - self.across);
        self.across = across;
    }

    /// Moves them apart a little, as far as they are in each other.
    fn part(&self, things: &mut [Thing]) {
        let apart = (self.deep - 0.0006).max(0.0) * 0.2;
        if apart == 0.0 {
            return;
        }
        let (nx, ny) = self.n;
        let a = things[self.thing].ease();
        let b = match self.other {
            Other::Thing(b) => things[b].ease(),
            Other::Wall(_) => 0.0,
        };
        let thing = &mut things[self.thing];
        thing.x += nx * apart * a / (a + b);
        thing.y += ny * apart * a / (a + b);
        if let Other::Thing(other) = self.other {
            things[other].x -= nx * apart * b / (a + b);
            things[other].y -= ny * apart * b / (a + b);
        }
    }
}

// --- Drawing -----------------------------------------------------------------------

/// How far a thing's picture reaches beyond the circle that it is while it
/// falls: the tips of a star and the corners of an own picture.
const REACH: f32 = 1.25;

/// The jar without anything in it, and what falls, each painted once.
struct Pictures {
    jar: Canvas,
    own: Option<Canvas>,
    things: HashMap<Kind, Canvas>,
    /// How wide each thing's picture is, in pixels.
    side: u32,
}

impl Pictures {
    fn new(style: &Style) -> Self {
        let height = style.height as f32;
        let side = (style.radius * 1.2 * REACH * 2.0 * height).ceil().max(8.0) as u32;
        Self {
            jar: paint_jar(style),
            own: own_picture(style, side),
            things: HashMap::new(),
            side,
        }
    }

    fn of(&mut self, kind: Kind) -> &Canvas {
        let side = self.side;
        match &self.own {
            Some(own) => own,
            None => (self.things.entry(kind)).or_insert_with(|| paint_thing(kind, side)),
        }
    }
}

/// The user's own picture in the middle of a square; an animated one shows
/// its first picture.
fn own_picture(style: &Style, side: u32) -> Option<Canvas> {
    let path = &style.picture;
    if path.as_os_str().is_empty() {
        return None;
    }
    // The longer side; its corners just reach the end of the circle.
    let room = side as f32 * 0.72;
    match (std::fs::read(path).map_err(|e| e.to_string()))
        .and_then(|bytes| decode_image_sized(&bytes, room.ceil() as u32))
    {
        Ok(picture) => {
            let (w, h) = (picture.width as f32, picture.height as f32);
            let scale = room / w.max(h).max(1.0);
            let (w, h) = (w * scale, h * scale);
            let middle = side as f32 / 2.0;
            let mut canvas = Canvas::new(side, side, [0; 4]);
            canvas.picture(
                picture.frame_at(0),
                (picture.width, picture.height),
                (middle - w / 2.0, middle - h / 2.0, w, h),
                1.0,
            );
            Some(canvas)
        }
        // The path is the user's own file; its name is fine in the log.
        Err(e) => {
            log::warn!("The jar: cannot load {}: {e}", path.display());
            None
        }
    }
}

/// Paints a canvas from the colour at each point, with smooth edges.
fn paint(canvas: &mut Canvas, color: impl Fn(f32, f32) -> Option<[u8; 3]>) {
    const FINE: usize = 4;
    let (w, h) = (canvas.width, canvas.height);
    for y in 0..h {
        for x in 0..w {
            let (mut sum, mut hits) = ([0.0f32; 3], 0.0f32);
            for i in 0..FINE * FINE {
                let at = |n: usize| (n as f32 + 0.5) / FINE as f32;
                let point = (x as f32 + at(i % FINE), y as f32 + at(i / FINE));
                if let Some(color) = color(point.0, point.1) {
                    hits += 1.0;
                    for (sum, c) in sum.iter_mut().zip(color) {
                        *sum += f32::from(c);
                    }
                }
            }
            if hits > 0.0 {
                let alpha = hits / (FINE * FINE) as f32;
                canvas.blend(x as i32, y as i32, sum.map(|c| c / hits), alpha);
            }
        }
    }
}

fn paint_thing(kind: Kind, side: u32) -> Canvas {
    let mut canvas = Canvas::new(side, side, [0; 4]);
    let middle = side as f32 / 2.0;
    paint(&mut canvas, |x, y| {
        let scale = REACH / middle;
        thing_color(kind, (x - middle) * scale, (y - middle) * scale)
    });
    canvas
}

fn darker(color: [u8; 3]) -> [u8; 3] {
    color.map(|c| (f32::from(c) * 0.6) as u8)
}

fn lighter(color: [u8; 3]) -> [u8; 3] {
    color.map(|c| c + (f32::from(255 - c) * 0.45) as u8)
}

/// The colour of a thing at a point; 1 is as far as its circle reaches.
fn thing_color(kind: Kind, x: f32, y: f32) -> Option<[u8; 3]> {
    let far = x.hypot(y);
    let dot = |cx: f32, cy: f32, r: f32| (x - cx).hypot(y - cy) < r;
    let boxed = |left: f32, top: f32, right: f32, bottom: f32| {
        (left..right).contains(&x) && (top..bottom).contains(&y)
    };
    match kind {
        Kind::Heart => {
            let inside = |scale: f32| {
                let (x, y) = (x * scale, 0.12 - y * scale);
                let round = x * x + y * y - 1.0;
                round.powi(3) - x * x * y.powi(3) < 0.0
            };
            let red = [0xFF, 0x4D, 0x6D];
            inside(1.12).then(|| {
                if !inside(1.28) {
                    darker(red)
                } else if dot(-0.42, -0.36, 0.17) {
                    lighter(lighter(red))
                } else {
                    red
                }
            })
        }
        Kind::Star => {
            // How far the star reaches in this direction.
            let fifth = std::f32::consts::TAU / 5.0;
            let turn = (x.atan2(-y).rem_euclid(fifth) - fifth / 2.0).abs();
            let (tip, notch) = (1.14, 0.58);
            let (sin, cos) = (fifth / 2.0).sin_cos();
            // The line from a notch, straight ahead, to the tip beside it.
            let (ax, ay, bx, by) = (notch, 0.0, tip * cos, tip * sin);
            let (dx, dy) = (turn.cos(), turn.sin());
            let reach = (ax * (by - ay) - ay * (bx - ax)) / (dx * (by - ay) - dy * (bx - ax));
            let violet = [0x91, 0x46, 0xFF];
            (far < reach).then(|| {
                if far > reach - 0.13 {
                    darker(violet)
                } else if far < reach * 0.55 {
                    lighter(violet)
                } else {
                    violet
                }
            })
        }
        Kind::Gift => {
            let (blue, ribbon) = ([0x3E, 0x8B, 0xFF], [0xFF, 0xD2, 0x3F]);
            let loops = |r: f32| dot(-0.24, -0.66, r) || dot(0.24, -0.66, r);
            if boxed(-0.8, -0.5, 0.8, -0.2) || boxed(-0.7, -0.2, 0.7, 0.72) {
                Some(if x.abs() < 0.14 {
                    ribbon
                } else if (-0.2..-0.12).contains(&y) {
                    darker(blue)
                } else if y < -0.2 {
                    lighter(blue)
                } else {
                    blue
                })
            } else {
                (loops(0.25) && !loops(0.11)).then_some(ribbon)
            }
        }
        Kind::Gem(color) => {
            // A cut stone: flat on top, a point below.
            let (top, edge, tip) = (-0.68, -0.22, 0.95);
            let half = if y < edge {
                0.55 + 0.4 * (y - top) / (edge - top)
            } else {
                0.95 * (tip - y) / (tip - edge)
            };
            ((top..tip).contains(&y) && x.abs() < half).then(|| {
                let inner = if y < edge { 0.3 } else { half * 0.42 };
                match (y < edge, x) {
                    (true, x) if x.abs() < inner => lighter(lighter(color)),
                    (true, _) => lighter(color),
                    (false, x) if x < -inner => lighter(color),
                    (false, x) if x > inner => darker(color),
                    _ => color,
                }
            })
        }
        Kind::Coin => {
            let gold = [0xFF, 0xC8, 0x33];
            (far < 1.0).then(|| {
                if far > 0.9 || (0.64..0.7).contains(&far) || boxed(-0.09, -0.4, 0.09, 0.4) {
                    darker(gold)
                } else if x + y < -0.5 && far > 0.7 {
                    lighter(gold)
                } else {
                    gold
                }
            })
        }
        Kind::Face => {
            let green = [0x5C, 0xD6, 0x7D];
            (far < 1.0).then(|| {
                let smile = (0.42..0.58).contains(&far) && y > 0.16;
                if far > 0.9 {
                    darker(green)
                } else if dot(-0.33, -0.22, 0.13) || dot(0.33, -0.22, 0.13) || smile {
                    [0x18, 0x30, 0x20]
                } else {
                    green
                }
            })
        }
    }
}

fn paint_jar(style: &Style) -> Canvas {
    let height = style.height as f32;
    let mut jar = Canvas::new((WIDE * height).round() as u32, style.height, [0; 4]);
    let [r, g, b, a] = rgba(style.glass);
    let color = [f32::from(r), f32::from(g), f32::from(b)];
    let strength = f32::from(a) / 255.0;
    let walls = outline();
    let ends = [walls[0], walls[walls.len() - 1]];
    for y in 0..jar.height {
        for x in 0..jar.width {
            let p = ((x as f32 + 0.5) / height, (y as f32 + 0.5) / height);
            let (from_middle, half) = ((p.0 - MIDDLE).abs(), half_width(p.1));
            let far = |to: (f32, f32)| (p.0 - to.0).hypot(p.1 - to.1);
            let glass = (walls.windows(2))
                .map(|w| far(nearest(p, w[0], w[1])))
                .fold(f32::MAX, f32::min);
            // The rim is thicker.
            let rim = far(ends[0]).min(far(ends[1])) - GLASS * 0.9;
            let edge = (0.5 - (glass.min(rim) - GLASS) * height).clamp(0.0, 1.0);
            let mut alpha = edge * 0.8;
            if from_middle < half {
                // The light falls in from the left.
                let shine = p.0 < MIDDLE && (0.80..0.86).contains(&(from_middle / half));
                let shine = shine && (SHOULDER.1..0.72).contains(&p.1);
                alpha = alpha.max(if shine { 0.3 } else { 0.1 });
            }
            jar.blend(x as i32, y as i32, color, alpha * strength);
        }
    }
    jar
}

fn draw(pictures: &mut Pictures, style: &Style, things: &[Thing]) -> Frame {
    let height = style.height as f32;
    let mut canvas = pictures.jar.clone();
    for thing in things {
        // Nothing appears or ends at the edge of the picture all at once.
        let from_edge = (thing.y + thing.r).min(1.0 + thing.r - thing.y);
        let alpha = (from_edge / (2.0 * thing.r)).clamp(0.0, 1.0);
        canvas.stamp(
            pictures.of(thing.kind),
            (thing.x * height, thing.y * height),
            thing.r * REACH * 2.0 * height,
            thing.angle / std::f32::consts::TAU,
            alpha,
        );
    }
    canvas.into_frame()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style() -> Style {
        Style {
            follows: true,
            subs: true,
            bits: true,
            tips: true,
            raids: true,
            picture: PathBuf::new(),
            radius: 0.034,
            height: 300,
            glass: 0xFFFF_FFFF,
        }
    }

    fn moment(did: Did, count: u32, at: Instant) -> Moment {
        Moment {
            did,
            name: "Ada".into(),
            count,
            at,
        }
    }

    /// Moves a jar on for so long and says whether everything rests then.
    fn run(jar: &mut Jar, start: Instant, from: f32, to: f32) -> bool {
        let step = Duration::from_secs_f32(TICK);
        let mut now = start + Duration::from_secs_f32(from);
        while now < start + Duration::from_secs_f32(to) {
            jar.go(now, step, style().radius);
            now += step;
        }
        !jar.moves()
    }

    fn inside(t: &Thing) -> bool {
        // A little less than its radius: they are pressed together a bit.
        (t.x - MIDDLE).abs() + t.r * 0.8 < half_width(t.y) && t.y + t.r * 0.8 < BOTTOM
    }

    #[test]
    fn what_falls_for_what() {
        let now = Instant::now();
        let of = |did, count| things(&moment(did, count, now));
        assert_eq!(of(Did::Follow, 0), (Kind::Heart, 1));
        assert_eq!(of(Did::Sub, 14), (Kind::Star, 1));
        assert_eq!(of(Did::Gift, 5), (Kind::Gift, 5));
        assert_eq!(of(Did::Gift, 1000).1, PER_EVENT);
        assert_eq!(of(Did::Cheer, 5), (Kind::Gem([0x97; 3]), 1));
        assert_eq!(of(Did::Cheer, 1250).1, 12);
        assert_eq!(of(Did::Raid, 0).1, 1);
        assert_eq!(of(Did::Tip, 1), (Kind::Coin, 1));
    }

    #[test]
    fn each_event_falls_once_and_only_if_wanted() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut jar = Jar::default();
        let mut style = style();
        style.follows = false;
        let moments = [
            moment(Did::Sub, 1, at(1)),
            moment(Did::Follow, 0, at(2)),
            moment(Did::Gift, 3, at(3)),
        ];
        jar.take(&moments[..2], &style);
        assert_eq!(jar.queue.len(), 1);
        jar.take(&moments, &style);
        jar.take(&moments, &style);
        assert_eq!(jar.queue.len(), 4);
        // More than there is room for: the latest stay.
        let many: Vec<_> = (4..24).map(|s| moment(Did::Gift, 100, at(s))).collect();
        jar.take(&many, &style);
        assert_eq!(jar.queue.len(), MOST);
    }

    #[test]
    fn things_come_to_rest_in_the_jar() {
        let start = Instant::now();
        let mut jar = Jar::default();
        jar.take(&[moment(Did::Gift, 30, start)], &style());
        assert!(run(&mut jar, start, 0.0, 9.0), "still moving");
        // They fall in at random: about once in 200 runs one bounces off
        // another and over the rim.
        assert!((29..=30).contains(&jar.world.things.len()));
        assert!(jar.world.things.iter().all(inside), "one is in the glass");
        // Nothing lies in another.
        for (i, a) in jar.world.things.iter().enumerate() {
            for b in &jar.world.things[i + 1..] {
                let far = (a.x - b.x).hypot(a.y - b.y);
                assert!(far > (a.r + b.r) * 0.85, "{far}");
            }
        }
        // At rest nothing changes.
        let before = jar.world.things.clone();
        run(&mut jar, start, 9.0, 10.0);
        assert_eq!(jar.world.things, before);
    }

    #[test]
    fn a_full_jar_runs_over() {
        let start = Instant::now();
        let mut jar = Jar::default();
        jar.take(
            &[
                moment(Did::Gift, 100, start),
                moment(Did::Gift, 100, start + Duration::from_millis(1)),
            ],
            &style(),
        );
        assert!(run(&mut jar, start, 0.0, 40.0), "still moving");
        let left = jar.world.things.len();
        assert!((50..180).contains(&left), "{left}");
        for thing in &jar.world.things {
            assert!(thing.y < RIM + 0.05 || inside(thing), "{thing:?}");
        }
    }

    #[test]
    fn an_example_goes_again() {
        let start = Instant::now();
        let mut jar = Jar::default();
        jar.take(&[moment(Did::Sub, 1, start)], &style());
        jar.sample(start);
        run(&mut jar, start, 0.0, 14.0);
        assert_eq!(jar.world.things.len(), 19);
        run(&mut jar, start, 14.0, 16.0);
        assert_eq!(jar.world.things.len(), 1);
        jar.empty();
        assert!(!jar.moves());
    }

    #[test]
    fn everything_has_a_picture() {
        let style = style();
        let mut pictures = Pictures::new(&style);
        let kinds = [
            Kind::Heart,
            Kind::Star,
            Kind::Gift,
            Kind::Gem([0x9C, 0x3E, 0xE8]),
            Kind::Coin,
            Kind::Face,
        ];
        let side = pictures.side;
        for kind in kinds {
            let picture = pictures.of(kind);
            assert_eq!(picture.pixel(side / 2, side / 2)[3], 255, "{kind:?}");
            assert_eq!(picture.pixel(0, 0)[3], 0, "{kind:?}");
        }
        let empty = draw(&mut pictures, &style, &[]);
        assert_eq!((empty.width, empty.height), (252, 300));
        let mut world = World::default();
        let new = Waiting {
            kind: Kind::Coin,
            sample: false,
        };
        world.drop_in(new, style.radius);
        world.things[0].y = 0.6;
        assert_ne!(draw(&mut pictures, &style, &world.things), empty);
    }
}
