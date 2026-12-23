//! Broadcast Performance Metrics: what Twitch needs to know with every
//! keyframe of a stream in several qualities (`docs/concept.md` §5.29).
//!
//! Each keyframe of each quality carries three messages: when the picture
//! was made, encoded and sent, how many frames the whole stream rendered,
//! lagged, dropped and sent since the last one, and how many this quality
//! took in, skipped and encoded. Twitch drops a stream without them.
//!
//! The messages' layout follows Amazon IVS' "Broadcast Software Integration
//! Guide" and libobs' `bpm.c`; the code is our own. They travel as H.264 SEI
//! messages ("user data unregistered", ISO/IEC 14496-10 D.1.7), each in a
//! NAL unit of its own before the picture.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use onyxcast_obs_sys as sys;

const TIMES: [u8; 16] = 0x0aecffe7_5272_4e2f_a62f_d19cd61a93b5u128.to_be_bytes();
const SESSION: [u8; 16] = 0xca60e71c_6a8b_4388_a377_151df7bf8ac2u128.to_be_bytes();
const RENDITION: [u8; 16] = 0xf1fbc1d5_101e_4fb5_a61e_b8ce3c07b8c0u128.to_be_bytes();

/// A timestamp's kind: an RFC 3339 text.
const RFC3339: u8 = 1;
/// The events a timestamp can belong to.
const COMPOSED: u8 = 1;
const ENCODE_REQUESTED: u8 = 2;
const ENCODE_DONE: u8 = 3;
const SENT: u8 = 4;

/// Frame counters at one moment, or their growth since the last one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Counters {
    /// The whole stream's: rendered, lagged, dropped, sent.
    session: [u32; 4],
    /// This quality's: taken in, skipped, encoded.
    rendition: [u32; 3],
}

impl Counters {
    fn since(self, last: Self) -> Self {
        Self {
            session: std::array::from_fn(|i| self.session[i].wrapping_sub(last.session[i])),
            rendition: std::array::from_fn(|i| self.rendition[i].wrapping_sub(last.rendition[i])),
        }
    }
}

/// When a frame passed each step, in ms since 1970; `None` if unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Times {
    composed: Option<u64>,
    requested: Option<u64>,
    done: Option<u64>,
    sent: u64,
}

/// `2024-05-31T12:26:03.591Z`
fn rfc3339(ms: u64) -> String {
    let (days, secs) = (ms / 86_400_000, ms / 1000 % 86_400);
    // Days to a date, counting years from March so that the leap day is a
    // year's last (era = 400 years).
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let date = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = era * 400 + year + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{date:02}T{:02}:{:02}:{:02}.{:03}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60,
        ms % 1000
    )
}

fn push_time(out: &mut Vec<u8>, event: u8, ms: u64) {
    out.extend_from_slice(&[RFC3339, event]);
    out.extend_from_slice(rfc3339(ms).as_bytes());
    out.push(0);
}

/// Counts are stored as "how many, less one" in the low four bits.
fn push_counters(out: &mut Vec<u8>, values: &[u32]) {
    out.push((values.len() - 1) as u8 & 0x0F);
    for (tag, value) in (1..).zip(values) {
        out.push(tag);
        out.extend_from_slice(&value.to_be_bytes());
    }
}

/// The three messages, as NAL units with their start codes.
fn messages(times: &Times, counters: &Counters) -> Vec<u8> {
    let mut stamps = Vec::from(TIMES);
    // Later steps only with the ones before them.
    let known = [
        (COMPOSED, times.composed),
        (ENCODE_REQUESTED, times.requested),
        (ENCODE_DONE, times.done),
    ];
    let known: Vec<_> = (known.iter())
        .map_while(|(event, ms)| Some((*event, (*ms)?)))
        .chain([(SENT, times.sent)])
        .collect();
    stamps.push((known.len() - 1) as u8 & 0x0F);
    for (event, ms) in known {
        push_time(&mut stamps, event, ms);
    }

    let counted = |id: [u8; 16], values: &[u32]| {
        let mut body = Vec::from(id);
        body.push(0);
        push_time(&mut body, SENT, times.sent);
        push_counters(&mut body, values);
        body
    };
    let session = counted(SESSION, &counters.session);
    let rendition = counted(RENDITION, &counters.rendition);
    [stamps, session, rendition]
        .iter()
        .flat_map(|b| sei(b))
        .collect()
}

/// One SEI message in a NAL unit (H.264 7.3.2.3 and B.1).
fn sei(body: &[u8]) -> Vec<u8> {
    let mut plain = vec![0x06, 5];
    plain.extend(std::iter::repeat_n(0xFF, body.len() / 255));
    plain.push((body.len() % 255) as u8);
    plain.extend_from_slice(body);
    // The end of the payload: a 1 bit, then zeroes.
    plain.push(0x80);

    let mut out = vec![0, 0, 0, 1];
    let mut zeroes = 0;
    for byte in plain {
        // Two zeroes and a small number would look like a start code.
        if zeroes == 2 && byte <= 3 {
            out.push(3);
            zeroes = 0;
        }
        out.push(byte);
        zeroes = if byte == 0 { zeroes + 1 } else { 0 };
    }
    out
}

/// Where the messages go in an Annex B access unit: before the first
/// slice, after everything that describes the picture.
fn slice_start(data: &[u8]) -> usize {
    (data.windows(4))
        .position(|w| w[..3] == [0, 0, 1] && (1..=5).contains(&(w[3] & 0x1F)))
        // A start code can have a third zero.
        .map(|at| at - usize::from(at > 0 && data[at - 1] == 0))
        .unwrap_or(data.len())
}

/// The counters of an output's qualities, by track.
#[derive(Default)]
pub(crate) struct Injector {
    tracks: Mutex<HashMap<usize, Counted>>,
}

/// A quality's counters at its last keyframe, and their growth up to it.
#[derive(Default)]
struct Counted {
    last: Counters,
    grown: Counters,
}

impl Injector {
    fn tracks(&self) -> std::sync::MutexGuard<'_, HashMap<usize, Counted>> {
        self.tracks.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The share of frames skipped between the last two keyframes, in the
    /// quality where it is worst.
    pub(crate) fn skipped_share(&self) -> f32 {
        (self.tracks().values())
            .map(|c| {
                let [taken, skipped, _] = c.grown.rendition;
                skipped as f32 / taken.max(1) as f32
            })
            .fold(0.0, f32::max)
            .min(1.0)
    }
}

/// From now on `output`'s keyframes carry the messages. Undo with
/// [`detach`] before releasing the output, then free the result.
///
/// # Safety
/// `output` must be live.
pub(crate) unsafe fn attach(output: *mut sys::obs_output_t) -> NonNull<Injector> {
    let param = NonNull::from(Box::leak(Box::<Injector>::default()));
    // SAFETY: per the contract; param lives until the caller frees it after
    // detach.
    unsafe {
        sys::obs_output_add_packet_callback(output, Some(on_packet), param.as_ptr().cast());
    }
    param
}

/// # Safety
/// `output` must be live and `param` come from [`attach`] on it.
pub(crate) unsafe fn detach(output: *mut sys::obs_output_t, param: NonNull<Injector>) {
    // SAFETY: per the contract. libobs takes the lock it calls back under,
    // so on_packet isn't running afterwards.
    unsafe {
        sys::obs_output_remove_packet_callback(output, Some(on_packet), param.as_ptr().cast());
    }
}

unsafe extern "C" fn on_packet(
    output: *mut sys::obs_output_t,
    packet: *mut sys::encoder_packet,
    time: *mut sys::encoder_packet_time,
    param: *mut c_void,
) {
    // SAFETY: libobs passes a live output, its own copy of the packet
    // (whose data it holds a reference to) and null or a valid time; param
    // is the Injector of attach. bmalloc never returns null.
    unsafe {
        let packet = &mut *packet;
        if packet.type_ != sys::OBS_ENCODER_VIDEO || !packet.keyframe || packet.data.is_null() {
            return;
        }
        let now = counters(output, packet.encoder);
        let grown = {
            let injector = &*param.cast::<Injector>();
            let mut tracks = injector.tracks();
            let track = tracks.entry(packet.track_idx);
            // The stream's first frame has nothing to compare with.
            let first = packet.pts == 0 || matches!(track, Entry::Vacant(_));
            let track = track.or_default();
            track.grown = if first {
                Counters::default()
            } else {
                now.since(track.last)
            };
            track.last = now;
            track.grown
        };
        let times = times(time.as_ref());
        let new = messages(&times, &grown);

        let data = std::slice::from_raw_parts(packet.data, packet.size);
        let (head, tail) = data.split_at(slice_start(data));
        // Encoded data has its reference count right in front.
        const COUNT: usize = size_of::<std::ffi::c_long>();
        let size = head.len() + new.len() + tail.len();
        let raw = sys::bmalloc(COUNT + size).cast::<u8>();
        raw.cast::<std::ffi::c_long>().write_unaligned(1);
        let mut at = raw.add(COUNT);
        for part in [head, new.as_slice(), tail] {
            ptr::copy_nonoverlapping(part.as_ptr(), at, part.len());
            at = at.add(part.len());
        }
        // Releasing clears the packet, so only on a copy.
        let mut old = *packet;
        sys::obs_encoder_packet_release(&raw mut old);
        packet.data = raw.add(COUNT);
        packet.size = size;
    }
}

/// # Safety
/// Both must be live.
unsafe fn counters(output: *mut sys::obs_output_t, encoder: *mut sys::obs_encoder_t) -> Counters {
    let count = |v: i32| u32::try_from(v).unwrap_or(0);
    // SAFETY: per the contract; these only read counters. The encoder's
    // video output lives while it runs.
    unsafe {
        let session = [
            sys::obs_get_total_frames(),
            sys::obs_get_lagged_frames(),
            count(sys::obs_output_get_frames_dropped(output)),
            count(sys::obs_output_get_total_frames(output)),
        ];
        let video = sys::obs_encoder_video(encoder);
        let rendition = if video.is_null() {
            [0; 3]
        } else {
            [
                sys::video_output_get_total_frames(video),
                sys::video_output_get_skipped_frames(video),
                sys::obs_encoder_get_encoded_frames(encoder),
            ]
        };
        Counters { session, rendition }
    }
}

/// libobs' times, which count from the PC's start, as times of day.
fn times(time: Option<&sys::encoder_packet_time>) -> Times {
    // SAFETY: no preconditions; reads a clock.
    let now = unsafe { sys::os_gettime_ns() };
    let today = (SystemTime::now().duration_since(UNIX_EPOCH)).unwrap_or(Duration::ZERO);
    let ms = |ns: u64| {
        let ago = Duration::from_nanos(now.saturating_sub(ns));
        today.saturating_sub(ago).as_millis() as u64
    };
    let Some(time) = time else {
        return Times {
            sent: ms(now),
            ..Times::default()
        };
    };
    Times {
        composed: Some(ms(time.cts)),
        requested: (time.fer > time.cts).then(|| ms(time.fer)),
        done: (time.ferc > time.fer).then(|| ms(time.ferc)),
        sent: ms(time.pir),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_rfc_3339() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(rfc3339(1_717_158_363_591), "2024-05-31T12:26:03.591Z");
        assert_eq!(rfc3339(1_709_164_800_000), "2024-02-29T00:00:00.000Z");
        assert_eq!(rfc3339(1_798_761_599_999), "2026-12-31T23:59:59.999Z");
    }

    /// The payloads in an Annex B stream of SEI units.
    fn payloads(data: &[u8]) -> Vec<Vec<u8>> {
        let mut starts: Vec<usize> = (0..data.len())
            .filter(|&i| data[i..].starts_with(&[0, 0, 0, 1]))
            .collect();
        starts.push(data.len());
        (starts.windows(2))
            .map(|w| {
                let unit = &data[w[0] + 4..w[1]];
                let mut plain: Vec<u8> = Vec::new();
                let mut zeroes = 0;
                for &b in unit {
                    if zeroes == 2 && b == 3 {
                        zeroes = 0;
                        continue;
                    }
                    plain.push(b);
                    zeroes = if b == 0 { zeroes + 1 } else { 0 };
                }
                assert_eq!(plain[..2], [6, 5]);
                assert_eq!(plain.last(), Some(&0x80));
                let size = usize::from(plain[2]);
                assert_eq!(plain.len(), 3 + size + 1);
                plain[3..3 + size].to_vec()
            })
            .collect()
    }

    #[test]
    fn three_messages_with_times_and_counts() {
        let times = Times {
            composed: Some(1000),
            requested: Some(1005),
            done: Some(1010),
            sent: 1020,
        };
        let counters = Counters {
            session: [120, 1, 0, 0x0100_0000],
            rendition: [120, 2, 118],
        };
        let all = payloads(&messages(&times, &counters));
        assert_eq!(all.len(), 3);
        let (ts, sm, erm) = (&all[0], &all[1], &all[2]);
        assert_eq!(ts[..16], TIMES);
        assert_eq!(ts[16], 3);
        assert_eq!(ts[17..19], [1, 1]);
        assert_eq!(&ts[19..43], b"1970-01-01T00:00:01.000Z");
        assert_eq!(ts[43..46], [0, 1, 2]);
        assert_eq!(ts.len(), 17 + 4 * 27);

        assert_eq!(sm[..16], SESSION);
        assert_eq!(sm[16..19], [0, 1, 4]);
        assert_eq!(sm[44], 3);
        let session = [1, 0, 0, 0, 120, 2, 0, 0, 0, 1, 3, 0, 0, 0, 0, 4, 1, 0, 0, 0];
        assert_eq!(sm[45..], session);

        assert_eq!(erm[..16], RENDITION);
        assert_eq!(erm[44], 2);
        assert_eq!(erm[45..], [1, 0, 0, 0, 120, 2, 0, 0, 0, 2, 3, 0, 0, 0, 118]);
    }

    #[test]
    fn later_times_need_the_earlier_ones() {
        let times = Times {
            composed: Some(1000),
            requested: None,
            done: Some(1010),
            sent: 1020,
        };
        let ts = &payloads(&messages(&times, &Counters::default()))[0];
        assert_eq!(ts[16], 1);
        assert_eq!(ts[44..46], [1, SENT]);
    }

    #[test]
    fn nothing_in_a_message_looks_like_a_start_code() {
        let unit = sei(&[0, 0, 1, 0, 0, 0, 0, 0, 3]);
        assert!(
            !unit[4..]
                .windows(3)
                .any(|w| w[0] == 0 && w[1] == 0 && w[2] < 3)
        );
        // A payload of 255 bytes and more has its size in several bytes.
        let long = sei(&[7; 300]);
        assert_eq!(long[4..8], [6, 5, 255, 45]);
    }

    #[test]
    fn messages_go_before_the_first_slice() {
        // AUD, SPS, PPS, IDR slice, IDR slice.
        let data = [
            0, 0, 0, 1, 9, 16, 0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 3, 0, 0, 1,
            0x65, 4,
        ];
        assert_eq!(slice_start(&data), 17);
        assert_eq!(slice_start(&[0, 0, 1, 0x65]), 0);
        assert_eq!(slice_start(&[0, 0, 0, 1, 0x67]), 5);
    }

    #[test]
    fn the_worst_quality_counts() {
        let injector = Injector::default();
        assert_eq!(injector.skipped_share(), 0.0);
        for (track, skipped) in [(0, 0), (1, 30)] {
            let grown = Counters {
                rendition: [120, skipped, 0],
                ..Counters::default()
            };
            let last = Counters::default();
            injector.tracks().insert(track, Counted { last, grown });
        }
        assert_eq!(injector.skipped_share(), 0.25);
    }

    #[test]
    fn counters_count_since_the_last_keyframe() {
        let last = Counters {
            session: [10, 0, 0, 5],
            rendition: [10, u32::MAX, 9],
        };
        let now = Counters {
            session: [130, 1, 0, 125],
            rendition: [130, 1, 129],
        };
        let grown = now.since(last);
        assert_eq!(grown.session, [120, 1, 0, 120]);
        assert_eq!(grown.rendition, [120, 2, 120]);
    }
}
