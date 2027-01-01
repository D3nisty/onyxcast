//! Live state in the UI: the stream's status and time, the mixer with its
//! level meters, and the stats panel (`docs/concept.md` §5.1).
//!
//! Meters read the core's shared levels directly (no events) at the rate set
//! in the settings (20 a second by default), and only while the mixer or the
//! mini window's desktop and mic meters can be seen. Stats come from the core
//! once a second while the stats panel is visible or an output runs.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use onyxcast_core::{
    AudioChannel, AudioInfo, Command, GateMode, METER_CHANNELS, OutputStats, Stats, StreamState,
    db_to_meter, fader_to_db,
};
use onyxcast_i18n::{decimal, tr};
use slint::{Model, SharedString, Timer, TimerMode, VecModel};

use crate::dock::PanelId;
use crate::docking::panel_visible;
use crate::raid_history::now;
use crate::{AudioRow, Shell, StatLine, current_shell, elapsed};

/// Meter updates a second the settings offer; 0 turns meters off. Each
/// update redraws part of the window, and with the software renderer every
/// redraw costs about 0.8 ms of the UI thread however little changed
/// (`docs/concept.md` §6), so the rate is the price.
pub(crate) const METER_RATES: [u32; 4] = [0, 10, 20, 30];
pub(crate) const DEFAULT_METER_RATE: u32 = onyxcast_core::DEFAULT_METER_RATE;
/// How often a hidden mixer checks whether it became visible.
const METER_IDLE: Duration = Duration::from_millis(400);
/// How fast a meter falls, and its peak marker, in meter positions per second
/// (1.0 = the full 60 dB scale).
const LEVEL_FALL: f32 = 1.5;
const PEAK_FALL: f32 = 0.25;
/// How long a peak marker stays before it falls.
const PEAK_HOLD: Duration = Duration::from_millis(1200);

#[derive(Clone, Copy, Default)]
struct ChannelMeter {
    level: f32,
    peak: f32,
    peak_at: Option<Instant>,
}

pub(crate) struct Live {
    pub(crate) audio: Rc<VecModel<AudioRow>>,
    /// Four meter positions per audio row (see `App.levels`).
    pub(crate) levels: Rc<VecModel<f32>>,
    /// Three values per audio row for a mic's voice activation (see
    /// `App.gate-levels`).
    pub(crate) gate_levels: Rc<VecModel<f32>>,
    /// The core's mixer entries, with their shared meters.
    pub(crate) audio_info: RefCell<Vec<AudioInfo>>,
    meters: RefCell<Vec<[ChannelMeter; METER_CHANNELS]>>,
    meter_timer: Timer,
    meter_fast: Cell<bool>,
    /// Updates a second, one of [`METER_RATES`].
    meter_rate: Cell<u32>,
    last_meter_tick: Cell<Option<Instant>>,

    pub(crate) stats: Rc<VecModel<StatLine>>,
    stats_watched: Cell<bool>,
    /// The stream's byte count at the last stats event, for its bitrate.
    last_stream_bytes: Cell<Option<(u64, Instant)>>,
    last_recording_bytes: Cell<Option<(u64, Instant)>>,
    pub(crate) destinations: crate::destinations::Destinations,
    /// The qualities the stream goes out in, if they are several.
    pub(crate) qualities: RefCell<Vec<onyxcast_core::StreamQuality>>,
    pub(crate) stream: RefCell<StreamState>,
    stream_timer: Timer,
}

impl Live {
    pub(crate) fn new(meter_rate: u32) -> Self {
        Self {
            audio: Rc::new(VecModel::default()),
            levels: Rc::new(VecModel::default()),
            gate_levels: Rc::new(VecModel::default()),
            audio_info: RefCell::new(Vec::new()),
            meters: RefCell::new(Vec::new()),
            meter_timer: Timer::default(),
            meter_fast: Cell::new(false),
            meter_rate: Cell::new(meter_rate),
            last_meter_tick: Cell::new(None),
            stats: Rc::new(VecModel::default()),
            stats_watched: Cell::new(false),
            last_stream_bytes: Cell::new(None),
            last_recording_bytes: Cell::new(None),
            destinations: Default::default(),
            qualities: RefCell::default(),
            stream: RefCell::new(StreamState::Idle),
            stream_timer: Timer::default(),
        }
    }

    /// The mixer entry for a global audio channel.
    pub(crate) fn audio(&self, channel: AudioChannel) -> Option<AudioInfo> {
        (self.audio_info.borrow().iter())
            .find(|a| a.channel == Some(channel))
            .cloned()
    }

    /// The mixer rows of desktop audio and the mic, for mini mode.
    pub(crate) fn channel_rows(&self) -> (i32, i32) {
        let info = self.audio_info.borrow();
        (
            channel_row(&info, AudioChannel::Desktop),
            channel_row(&info, AudioChannel::Mic),
        )
    }

    /// The mixer entry `id`, as the core last sent it.
    pub(crate) fn audio_entry(&self, id: u64) -> Option<AudioInfo> {
        (self.audio_info.borrow().iter())
            .find(|a| a.id == id)
            .cloned()
    }

    pub(crate) fn stop(&self) {
        self.meter_timer.stop();
        self.stream_timer.stop();
    }
}

// --- Stream -----------------------------------------------------------------------

pub(crate) fn stream_changed(shell: &Shell, state: StreamState) {
    let name = match state {
        StreamState::Idle => "idle",
        StreamState::Connecting => "connecting",
        StreamState::Live { .. } => "live",
        StreamState::Reconnecting => "reconnecting",
        StreamState::Stopping => "stopping",
    };
    shell.each_app(|app| app.set_stream_state(name.into()));
    let live = &shell.live;
    match state {
        StreamState::Live { since } => {
            let time = elapsed(since);
            shell.each_app(|app| app.set_stream_time(time.as_str().into()));
            live.stream_timer
                .start(TimerMode::Repeated, Duration::from_secs(1), move || {
                    if let Some(shell) = current_shell() {
                        let time = elapsed(since);
                        shell.each_app(|app| app.set_stream_time(time.as_str().into()));
                    }
                });
        }
        StreamState::Idle => {
            live.stream_timer.stop();
            live.last_stream_bytes.set(None);
            shell.each_app(|app| app.set_stream_health("".into()));
        }
        StreamState::Connecting | StreamState::Reconnecting | StreamState::Stopping => {}
    }
    // Losing the connection for a moment doesn't end the stream.
    match state {
        StreamState::Live { .. } => shell.widgets.set_live(true, now()),
        StreamState::Idle => shell.widgets.set_live(false, now()),
        _ => {}
    }
    crate::loudness::stream_changed(shell, &state);
    crate::report_panel::stream_changed(shell, &state);
    crate::game_overlay::stream_changed(shell, &state);
    *live.stream.borrow_mut() = state;
    crate::platforms::stream_changed(shell);
    crate::viewers::update(shell);
    crate::chat_bot::update(shell);
    crate::tray::update(shell);
    crate::overlay_window::air_changed(shell);
    crate::game_overlay::signs_changed(shell);
}

// --- Mixer ------------------------------------------------------------------------

pub(crate) fn mixer_changed(shell: &Shell, entries: Vec<AudioInfo>) {
    crate::levels::set(&entries);
    let live = &shell.live;
    let mut shown = 0..;
    let rows: Vec<AudioRow> = entries
        .iter()
        .map(|a| AudioRow {
            id: a.id as i32,
            name: a.name.as_str().into(),
            muted: a.state.muted,
            fader: a.state.fader,
            fader_label: fader_label(a.state.fader),
            has_meter: a.meter.is_some(),
            tracks: a.state.tracks.mask() as i32,
            hidden: a.state.hidden,
            place: if a.state.hidden {
                -1
            } else {
                shown.next().unwrap_or_default()
            },
            gate_mode: match (&a.gate, a.state.gate.mode) {
                (None, _) => -1,
                (Some(_), GateMode::Off) => 0,
                (Some(_), GateMode::Auto) => 1,
                (Some(_), GateMode::Manual) => 2,
            },
            listening: a.listening,
            monitor: a.state.monitor,
            echo: a.echo,
            sync: a.state.sync_offset,
            // As in OBS: libobs delays only what has a picture there.
            sync_unheard: a.state.monitor && a.state.sync_offset != 0 && a.channel.is_some(),
            balance: a.state.balance,
            push_mode: crate::audio_push::mode_index(a.state.push.mode),
            push_key: (a.state.push.key).map_or_else(Default::default, |k| k.label().into()),
            push_delay: a.state.push.delay_ms as i32,
            ducking: if a.is_mic {
                -1
            } else {
                a.state.ducking.on.into()
            },
            ducking_db: a.state.ducking.by_db as i32,
        })
        .collect();
    // Keep meter state for entries that stay.
    let same_entries = {
        let old = live.audio_info.borrow();
        old.len() == entries.len() && old.iter().zip(&entries).all(|(a, b)| a.id == b.id)
    };
    if !same_entries {
        *live.meters.borrow_mut() = vec![Default::default(); entries.len()];
        live.levels.set_vec(vec![0.0; entries.len() * 4]);
        live.gate_levels.set_vec(vec![0.0; entries.len() * 3]);
    }
    crate::docking::set_rows(&live.audio, rows);
    let hidden = entries.iter().filter(|a| a.state.hidden).count() as i32;
    shell.each_app(|app| app.set_hidden_audio(hidden));
    *live.audio_info.borrow_mut() = entries;
    crate::docking::update_mini_audio(shell);
    crate::captions::channels_changed(shell);
    crate::game_overlay::signs_changed(shell);
    panels_changed(shell);
}

/// A fader's level as the mixer shows it: "-6.0 dB" ("-6,0 dB" in German)
/// or "-inf dB".
fn fader_label(fader: f32) -> SharedString {
    let db = fader_to_db(fader);
    if db.is_finite() {
        format!("{} dB", decimal(f64::from(db), 1)).into()
    } else {
        "-inf dB".into()
    }
}

/// Shows the mixer's levels with the UI language's decimal sign after it
/// changed.
pub(crate) fn refresh_texts(shell: &Shell) {
    let audio = &shell.live.audio;
    for i in 0..audio.row_count() {
        if let Some(mut row) = audio.row_data(i) {
            let label = fader_label(row.fader);
            if row.fader_label != label {
                row.fader_label = label;
                audio.set_row_data(i, row);
            }
        }
    }
}

/// The row of `channel` among the mixer entries, or -1 if it has none (no
/// mic, say).
fn channel_row(entries: &[AudioInfo], channel: AudioChannel) -> i32 {
    (entries.iter())
        .position(|a| a.channel == Some(channel))
        .and_then(|i| i32::try_from(i).ok())
        .unwrap_or(-1)
}

/// Which meters someone can see now.
#[derive(Clone, Copy, Debug, PartialEq)]
enum MeterScope {
    /// The mixer panel: every row.
    Mixer,
    /// The mini window: the first desktop audio and mic only.
    Mini,
}

impl MeterScope {
    /// Whether a row with this channel gets its meter moved. The mixer
    /// doesn't show hidden rows; the mini window shows its channels anyway.
    fn covers(self, channel: Option<AudioChannel>, hidden: bool) -> bool {
        match self {
            Self::Mixer => !hidden,
            Self::Mini => channel.is_some_and(AudioChannel::is_primary),
        }
    }
}

/// The meters that can be seen now, if any. Mini mode hides the mixer.
fn meter_scope(shell: &Shell) -> Option<MeterScope> {
    if crate::docking::mini_visible(shell) {
        Some(MeterScope::Mini)
    } else if panel_visible(shell, PanelId::Mixer) {
        Some(MeterScope::Mixer)
    } else {
        None
    }
}

/// A panel opened, closed, moved or the app went into or out of mini mode:
/// start or stop the meters and the stats.
pub(crate) fn panels_changed(shell: &Shell) {
    let live = &shell.live;
    let watch = panel_visible(shell, PanelId::Stats);
    if watch != live.stats_watched.get() {
        live.stats_watched.set(watch);
        shell.commands.send(Command::WatchStats(watch));
    }
    crate::watch_scene_pictures(shell);
    crate::services::update_animation(shell);
    crate::twitch_actions::panels_changed(shell);
    crate::watch::panels_changed(shell);
    crate::camera::panels_changed(shell);
    crate::loudness::panels_changed(shell);
    // "Hear yourself" stops with the mixer it was switched on in: closed
    // or in mini mode, its row and the way to stop are gone (§5.20).
    if !crate::docking::panel_shown(shell, PanelId::Mixer) || crate::docking::mini_active(shell) {
        let listening = (live.audio_info.borrow().iter())
            .find(|a| a.listening)
            .map(|a| a.id);
        if let Some(id) = listening {
            shell.commands.send(Command::SetAudioListen(id, false));
        }
    }
    // The mixer panel and mini mode share one timer and one levels model.
    let meters_open = (crate::docking::panel_shown(shell, PanelId::Mixer)
        || crate::docking::mini_active(shell))
        && !live.audio_info.borrow().is_empty()
        && live.meter_rate.get() > 0;
    if !meters_open {
        live.meter_timer.stop();
        live.meter_fast.set(false);
    } else if !live.meter_timer.running() {
        meter_tick(shell);
    }
}

/// Moves the meters, then schedules the next tick: fast while the mixer or
/// the mini window is visible, slow (just checking) while hidden or
/// minimised.
fn meter_tick(shell: &Shell) {
    let live = &shell.live;
    let scope = meter_scope(shell);
    let visible = scope.is_some();
    if let Some(scope) = scope {
        update_meters(live, scope);
    } else {
        live.last_meter_tick.set(None);
    }
    if visible != live.meter_fast.get() || !live.meter_timer.running() {
        live.meter_fast.set(visible);
        let interval = if visible {
            Duration::from_millis(1000 / u64::from(live.meter_rate.get().max(1)))
        } else {
            METER_IDLE
        };
        live.meter_timer.start(TimerMode::Repeated, interval, || {
            if let Some(shell) = current_shell() {
                meter_tick(&shell);
            }
        });
    }
}

/// Changes how often the meters update (see [`METER_RATES`]); 0 turns
/// them off and empties them.
pub(crate) fn set_meter_rate(shell: &Shell, rate: u32) {
    let live = &shell.live;
    let rate = nearest_rate(rate);
    if rate == live.meter_rate.get() {
        return;
    }
    live.meter_rate.set(rate);
    live.meter_timer.stop();
    live.meter_fast.set(false);
    if rate == 0 {
        let len = live.levels.row_count();
        live.levels.set_vec(vec![0.0; len]);
        for meter in live.meters.borrow_mut().iter_mut() {
            *meter = Default::default();
        }
    }
    panels_changed(shell);
}

/// The offered rate closest to `rate`.
pub(crate) fn nearest_rate(rate: u32) -> u32 {
    (METER_RATES.into_iter())
        .min_by_key(|&r| r.abs_diff(rate))
        .unwrap_or(DEFAULT_METER_RATE)
}

fn update_meters(live: &Live, scope: MeterScope) {
    let now = Instant::now();
    let dt = live
        .last_meter_tick
        .replace(Some(now))
        .map_or(0.0, |t| (now - t).as_secs_f32().min(0.2));
    let info = live.audio_info.borrow();
    let mut meters = live.meters.borrow_mut();
    for (i, entry) in info.iter().enumerate() {
        if !scope.covers(entry.channel, entry.state.hidden) {
            continue;
        }
        if scope == MeterScope::Mixer
            && let Some(gate) = &entry.gate
        {
            update_gate(live, i, &gate.0, entry.state.gate.mode);
        }
        let Some(levels) = entry.meter.as_ref().map(|m| m.get()) else {
            continue;
        };
        let Some(state) = meters.get_mut(i) else {
            continue;
        };
        for (channel, level) in state.iter_mut().zip(levels) {
            let now_level = db_to_meter(level.magnitude);
            channel.level = now_level.max(channel.level - LEVEL_FALL * dt);
            let now_peak = db_to_meter(level.peak);
            let held = channel.peak_at.is_some_and(|t| now - t < PEAK_HOLD);
            if now_peak >= channel.peak {
                channel.peak = now_peak;
                channel.peak_at = Some(now);
            } else if !held {
                channel.peak = (channel.peak - PEAK_FALL * dt).max(now_peak);
            }
        }
        let [left, right] = *state;
        // Steps of half a dB: about two pixels on a wide meter, and a
        // steady level changes nothing, so nothing redraws.
        let quantize = |v: f32| (v * 120.0).round() / 120.0;
        let values = [left.level, right.level, left.peak, right.peak];
        for (k, value) in values.into_iter().enumerate() {
            let index = i * 4 + k;
            let value = quantize(value);
            if live.levels.row_data(index).is_some_and(|old| old != value) {
                live.levels.set_row_data(index, value);
            }
        }
    }
}

/// Moves a mic's input sensitivity meter (row `i`).
fn update_gate(live: &Live, i: usize, gate: &onyxcast_core::GateLevels, mode: GateMode) {
    let quantize = |v: f32| (v * 120.0).round() / 120.0;
    let values = [
        quantize(db_to_meter(gate.input_db())),
        quantize(db_to_meter(gate.threshold_db())),
        if mode != GateMode::Off && gate.is_open() {
            1.0
        } else {
            0.0
        },
    ];
    for (k, value) in values.into_iter().enumerate() {
        let index = i * 3 + k;
        if live
            .gate_levels
            .row_data(index)
            .is_some_and(|old| old != value)
        {
            live.gate_levels.set_row_data(index, value);
        }
    }
}

// --- Stats ------------------------------------------------------------------------

pub(crate) fn stats_changed(shell: &Shell, stats: &Stats) {
    crate::report_panel::tick(shell, stats);
    crate::game_overlay::stats_changed(shell, stats);
    let live = &shell.live;
    let now = Instant::now();
    let stream_kbps = stats
        .stream
        .as_ref()
        .and_then(|s| bitrate(&live.last_stream_bytes, s.total_bytes, now));
    let recording_kbps = stats
        .recording
        .as_ref()
        .and_then(|s| bitrate(&live.last_recording_bytes, s.total_bytes, now));
    if stats.recording.is_none() {
        live.last_recording_bytes.set(None);
    }

    let health = stats.stream.as_ref().map(|s| {
        let rate = stream_kbps.map_or(String::new(), |k| format!("{k:.0} kb/s · "));
        let all = crate::destinations::stats_changed(shell, &stats.destinations);
        let all = all.unwrap_or_else(|| {
            let dropped = dropped_label(s.dropped_frames, s.total_frames);
            format!("{rate}{dropped}")
        });
        format!("{}{all}", delay_label(s.delay_secs))
    });
    let health = health.unwrap_or_default();
    shell.each_app(|app| app.set_stream_health(health.as_str().into()));

    let lagged_share = share(
        u64::from(stats.lagged_frames),
        u64::from(stats.total_frames),
    );
    let mut lines = vec![
        line("FPS", decimal(stats.fps, 1), false),
        line(
            tr!("Render time"),
            format!("{} ms", decimal(stats.frame_time_ms, 2)),
            false,
        ),
        line(
            tr!("Skipped frames (render)"),
            format!(
                "{} ({})",
                stats.lagged_frames,
                percent(
                    u64::from(stats.lagged_frames),
                    u64::from(stats.total_frames)
                )
            ),
            lagged_share > 0.01,
        ),
        line(
            "CPU (Onyxcast)",
            format!("{} %", decimal(stats.cpu_percent, 1)),
            stats.cpu_percent > 50.0,
        ),
    ];
    if !stats.destinations.is_empty() {
        lines.extend(crate::destinations::stat_lines(shell, &stats.destinations));
    } else if let Some(s) = &stats.stream {
        lines.extend(output_lines(tr!("Stream"), s, stream_kbps, false));
    }
    if stats.stream.is_some() {
        lines.extend(crate::enhanced::stat_lines(shell));
    }
    if let Some(s) = &stats.recording {
        lines.extend(output_lines(tr!("Recording"), s, recording_kbps, false));
    }
    if stats.stream.is_none() && stats.recording.is_none() {
        lines.push(line(tr!("Outputs"), tr!("idle").into(), false));
    }
    crate::docking::set_rows(&live.stats, lines);
}

/// `brief`: one of several destinations, so without what they share or
/// what matters less.
pub(crate) fn output_lines(
    name: &str,
    s: &OutputStats,
    kbps: Option<f64>,
    brief: bool,
) -> Vec<StatLine> {
    let mut lines = vec![
        line(
            &tr!("{0} bitrate", name),
            kbps.map_or("…".into(), |k| format!("{k:.0} kb/s")),
            false,
        ),
        line(
            &tr!("{0} dropped frames", name),
            format!(
                "{} ({})",
                s.dropped_frames,
                percent(s.dropped_frames, s.total_frames)
            ),
            drops_many(s),
        ),
    ];
    if s.congestion > 0.0 || s.reconnecting {
        lines.push(line(
            &tr!("{0} congestion", name),
            if s.reconnecting {
                tr!("reconnecting").into()
            } else {
                format!("{:.0} %", s.congestion * 100.0)
            },
            s.reconnecting || s.congestion > 0.5,
        ));
    }
    if brief {
        return lines;
    }
    lines.push(line(
        &tr!("{0} data", name),
        format!("{} MB", decimal(s.total_bytes as f64 / 1e6, 1)),
        false,
    ));
    if s.delay_secs > 0 {
        lines.push(line(
            &tr!("{0} delay", name),
            format!("{} s", s.delay_secs),
            false,
        ));
    }
    lines
}

/// "3 dropped (0.1 %)".
pub(crate) fn dropped_label(dropped: u64, total: u64) -> String {
    tr!("{0} dropped ({1})", dropped, percent(dropped, total))
}

/// Whether viewers can notice how many frames it drops.
pub(crate) fn drops_many(s: &OutputStats) -> bool {
    share(s.dropped_frames, s.total_frames) > 0.005
}

/// `"Delay 20 s · "` while the stream is delayed, so the streamer knows
/// chat sees them late; empty otherwise.
fn delay_label(secs: u32) -> String {
    if secs > 0 {
        tr!("Delay {0} s · ", secs)
    } else {
        String::new()
    }
}

fn line(label: &str, value: String, warn: bool) -> StatLine {
    StatLine {
        label: label.into(),
        value: value.into(),
        warn,
    }
}

/// kbit/s since the last call, or `None` for the first.
pub(crate) fn bitrate(
    last: &Cell<Option<(u64, Instant)>>,
    bytes: u64,
    now: Instant,
) -> Option<f64> {
    let previous = last.replace(Some((bytes, now)));
    let (then_bytes, then) = previous?;
    let secs = (now - then).as_secs_f64();
    (secs > 0.1 && bytes >= then_bytes).then(|| (bytes - then_bytes) as f64 * 8.0 / 1000.0 / secs)
}

fn share(part: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 / total as f64
    }
}

fn percent(part: u64, total: u64) -> String {
    format!("{} %", decimal(share(part, total) * 100.0, 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_labels() {
        assert_eq!(delay_label(0), "");
        assert_eq!(delay_label(20), "Delay 20 s · ");
    }

    #[test]
    fn bitrates_and_shares() {
        let last = Cell::new(None);
        let t = Instant::now();
        assert_eq!(bitrate(&last, 0, t), None);
        let kbps = bitrate(&last, 750_000, t + Duration::from_secs(1)).unwrap();
        assert!((kbps - 6000.0).abs() < 1.0);
        // A restarted output (fewer bytes) gives no rate.
        assert_eq!(bitrate(&last, 10, t + Duration::from_secs(2)), None);
        assert_eq!(percent(1, 200), "0.5 %");
        assert_eq!(percent(0, 0), "0.0 %");
    }

    fn entry(id: u64, channel: Option<AudioChannel>) -> AudioInfo {
        AudioInfo {
            id,
            channel,
            name: format!("audio {id}"),
            state: Default::default(),
            meter: None,
            gate: None,
            is_mic: false,
            listening: false,
            echo: false,
        }
    }

    #[test]
    fn mini_finds_desktop_and_mic() {
        let entries = [
            entry(1, Some(AudioChannel::Desktop)),
            entry(2, Some(AudioChannel::Mic)),
            entry(3, None),
        ];
        assert_eq!(channel_row(&entries, AudioChannel::Desktop), 0);
        assert_eq!(channel_row(&entries, AudioChannel::Mic), 1);
        // No mic (the device could not be opened): its row is missing.
        let entries = [entry(1, None), entry(2, Some(AudioChannel::Desktop))];
        assert_eq!(channel_row(&entries, AudioChannel::Desktop), 1);
        assert_eq!(channel_row(&entries, AudioChannel::Mic), -1);
        assert_eq!(channel_row(&[], AudioChannel::Desktop), -1);
    }

    #[test]
    fn mini_moves_only_its_meters() {
        assert!(MeterScope::Mixer.covers(None, false));
        assert!(MeterScope::Mixer.covers(Some(AudioChannel::Mic), false));
        assert!(MeterScope::Mini.covers(Some(AudioChannel::Desktop), false));
        assert!(MeterScope::Mini.covers(Some(AudioChannel::Mic), false));
        // A scene's audio source isn't in the mini window.
        assert!(!MeterScope::Mini.covers(None, false));
        // Nor are Desktop Audio 2 and Mic/Aux 2–4.
        assert!(!MeterScope::Mini.covers(Some(AudioChannel::Desktop2), false));
        assert!(!MeterScope::Mini.covers(Some(AudioChannel::Mic3), false));
        assert!(MeterScope::Mixer.covers(Some(AudioChannel::Mic4), false));
        // A channel hidden in the mixer has no meter to move there, but
        // mini mode still shows its desktop audio and mic.
        assert!(!MeterScope::Mixer.covers(Some(AudioChannel::Mic), true));
        assert!(MeterScope::Mini.covers(Some(AudioChannel::Mic), true));
    }
}
