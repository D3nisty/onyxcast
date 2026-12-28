//! The settings the setup wizard recommends (`docs/concept.md` §5.28):
//! from what the user wants to do, the PC, the upload and the service.
//!
//! Careful on purpose. A stream that stutters is worse than one that is a
//! little less sharp, so it leaves room in the upload and never asks more
//! of the PC than it should manage next to a game.

use onyxcast_i18n::tr;

use crate::platform;
use crate::{PcInfo, Profile, Recommended, ServiceLimits, VideoEncoder, VideoProfile};

/// What the user wants to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Purpose {
    #[default]
    Stream,
    Record,
    Both,
    VirtualCamera,
}

impl Purpose {
    pub fn streams(self) -> bool {
        matches!(self, Self::Stream | Self::Both)
    }

    pub fn records(self) -> bool {
        matches!(self, Self::Record | Self::Both)
    }
}

/// What the advice is based on.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub purpose: Purpose,
    /// Measured or typed in, in kbit/s.
    pub upload_kbps: Option<u32>,
    /// How many destinations share the upload; 0 counts as one.
    pub destinations: u32,
    pub pc: PcInfo,
    pub recommended: Recommended,
    pub limits: ServiceLimits,
    /// The canvas to keep, because scenes are laid out on it; `None` on a
    /// fresh install, which gets one that fits the monitor.
    pub canvas: Option<(u32, u32)>,
}

/// A setting the advice covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Advised {
    Canvas,
    Picture,
    Encoder,
    VideoBitrate,
    Keyframes,
    AudioBitrate,
    RecordingQuality,
}

impl Advised {
    /// Its name in the summary.
    pub fn label(self) -> &'static str {
        match self {
            Self::Canvas => tr!("Canvas"),
            Self::Picture => tr!("Picture"),
            Self::Encoder => tr!("Encoder"),
            Self::VideoBitrate => tr!("Video bitrate"),
            Self::Keyframes => tr!("Keyframes"),
            Self::AudioBitrate => tr!("Audio bitrate"),
            Self::RecordingQuality => tr!("Recording quality"),
        }
    }

    /// What it is in `profile`, in words.
    pub fn value(self, profile: &Profile, nvenc: bool) -> String {
        let (v, e) = (&profile.video, &profile.encoder);
        match self {
            Self::Canvas => format!("{}×{}", v.base_width, v.base_height),
            Self::Picture => tr!("{0}×{1} at {2} FPS", v.output_width, v.output_height, v.fps),
            Self::Encoder if uses_nvenc(e.video, nvenc) => platform::H264_LABEL.into(),
            Self::Encoder => "x264".into(),
            Self::VideoBitrate => tr!("{0} kb/s, constant", e.video_bitrate_kbps),
            Self::Keyframes => tr!("every {0} s", e.keyframe_secs),
            Self::AudioBitrate => tr!("{0} kb/s", e.audio_bitrate_kbps),
            Self::RecordingQuality => {
                tr!("{0} (constant quality)", profile.recording.quality)
            }
        }
    }
}

fn uses_nvenc(encoder: VideoEncoder, nvenc: bool) -> bool {
    nvenc && encoder != VideoEncoder::X264
}

/// One setting of the advice and the reason for it, in one short sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub setting: Advised,
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recommendation {
    pub purpose: Purpose,
    pub video: VideoProfile,
    /// Whether NVENC encodes, or else x264.
    pub nvenc: bool,
    /// Only used for a stream, whose bitrate is constant.
    pub video_kbps: u32,
    pub audio_kbps: u32,
    pub keyframe_secs: u32,
    /// Only used for recordings, whose quality is constant.
    pub quality: u32,
    pub choices: Vec<Choice>,
}

impl Recommendation {
    /// Puts the advice into a profile. What the purpose doesn't need stays
    /// as it was.
    pub fn apply(&self, profile: &mut Profile) {
        profile.video = self.video;
        // "Automatic" picks the right one; a choice that comes to the same
        // stays.
        if uses_nvenc(profile.encoder.video, self.nvenc) != self.nvenc {
            profile.encoder.video = VideoEncoder::Auto;
        }
        if self.purpose.streams() {
            profile.encoder.video_bitrate_kbps = self.video_kbps;
            profile.encoder.audio_bitrate_kbps = self.audio_kbps;
            profile.encoder.keyframe_secs = self.keyframe_secs;
        }
        if self.purpose.records() {
            profile.recording.quality = self.quality;
        }
    }
}

/// How much of the upload a stream may take, in percent: the rest is for
/// the game, voice chat and the line's bad moments.
const UPLOAD_SHARE: u32 = 72;
/// What is assumed without a measurement, in kbit/s.
const ASSUMED_UPLOAD: u32 = 6500;
/// The most for a service that doesn't say what it takes, in kbit/s.
const CAREFUL_MAX: u32 = 6000;
/// Below this much free space recordings are made smaller.
const LITTLE_SPACE: u64 = 50 * 1_000_000_000;

/// A picture size (its short side) and frame rate a stream can have.
struct Step {
    short: u32,
    fps: u32,
    /// The bitrate it takes to look good, in kbit/s.
    needs: u32,
    /// More than this isn't worth it.
    enough: u32,
}

const fn step(short: u32, fps: u32, needs: u32, enough: u32) -> Step {
    Step {
        short,
        fps,
        needs,
        enough,
    }
}

/// Best first. Smooth before sharp: most people stream games.
const STEPS: [Step; 6] = [
    step(1080, 60, 6000, 12_000),
    step(720, 60, 4000, 6000),
    step(1080, 30, 4500, 8000),
    step(720, 30, 2500, 4000),
    step(480, 30, 1200, 2000),
    step(360, 30, 600, 1000),
];

/// Whether x264 manages this next to a game, by the processor's threads.
fn cpu_manages(threads: usize, short: u32, fps: u32) -> bool {
    let (max_short, max_fps) = match threads {
        24.. => (1080, 60),
        12.. => (720, 60),
        6.. => (720, 30),
        _ => (480, 30),
    };
    short <= max_short && fps <= max_fps
}

/// The canvas scaled so that its short side is `short`, in even numbers.
fn scaled((width, height): (u32, u32), short: u32) -> (u32, u32) {
    let side = width.min(height).max(1);
    if short >= side {
        return (width, height);
    }
    let scale =
        |v: u32| ((u64::from(v) * u64::from(short) + u64::from(side)) / (2 * u64::from(side))) * 2;
    (scale(width) as u32, scale(height) as u32)
}

/// The canvas for a fresh install: the monitor, if it has the shape that
/// streams have and a size the PC renders easily.
fn canvas_for(monitor: Option<(u32, u32, Option<u32>)>) -> (u32, u32) {
    match monitor {
        Some((w, h, _)) if w * 9 == h * 16 && (720..=1440).contains(&h) => (w, h),
        Some((w, h, _)) if w.min(h) < 1080 && w >= 1280 => (1280, 720),
        _ => (1920, 1080),
    }
}

/// The advice for `facts`.
pub fn recommend(facts: &Facts) -> Recommendation {
    let pc = &facts.pc;
    let canvas = facts.canvas.unwrap_or_else(|| canvas_for(pc.monitor));
    let mut choices = Vec::new();
    let mut choose = |setting, why| choices.push(Choice { setting, why });
    if facts.canvas.is_none() {
        let why = tr!("Your scenes are laid out on it; it suits your monitor.");
        choose(Advised::Canvas, why.to_owned());
    }
    let refresh = pc.monitor.and_then(|(_, _, hz)| hz).unwrap_or(60);
    // 59 stands for 59.94.
    let smooth = refresh >= 59;

    let stream = facts
        .purpose
        .streams()
        .then(|| stream_size(facts, canvas, smooth));
    let (size, fps) = match &stream {
        Some(s) => (s.size, s.fps),
        None if facts.purpose == Purpose::VirtualCamera => (scaled(canvas, 1080), 30),
        None if pc.nvenc => (canvas, if smooth { 60 } else { 30 }),
        None => {
            // Without a graphics card that encodes, the processor decides.
            let short = canvas.0.min(canvas.1);
            let step = (STEPS.iter())
                .filter(|s| smooth || s.fps <= 30)
                .find(|s| cpu_manages(pc.cpu_threads, s.short, s.fps))
                .unwrap_or(&STEPS[4]);
            (scaled(canvas, step.short.min(short)), step.fps)
        }
    };
    choose(
        Advised::Picture,
        match (&stream, facts.purpose) {
            (Some(s), _) => s.why.clone(),
            (None, Purpose::VirtualCamera) => {
                tr!("What video calls can show; more would only cost power.").into()
            }
            (None, _) if pc.nvenc && refresh > 61 => {
                tr!("Your whole canvas at 60 pictures a second, smooth in every player.").into()
            }
            (None, _) if pc.nvenc => tr!("Your whole canvas, as smooth as your monitor.").into(),
            (None, _) => tr!("What your processor can encode next to a game.").into(),
        },
    );
    if facts.purpose != Purpose::VirtualCamera {
        choose(
            Advised::Encoder,
            if pc.nvenc {
                tr!("Your graphics card has a chip for it, so games keep their speed.")
            } else {
                tr!("The processor encodes, as there is no NVENC on this PC.")
            }
            .into(),
        );
    }
    let (video_kbps, audio_kbps) = stream.as_ref().map_or((6000, 160), |s| (s.kbps, s.audio));
    let keyframe_secs = facts.recommended.keyframe_secs.unwrap_or(2).clamp(1, 10);
    if let Some(s) = &stream {
        choose(Advised::VideoBitrate, s.bitrate_why.clone());
        choose(
            Advised::Keyframes,
            if facts.recommended.keyframe_secs.is_some() {
                tr!("The service asks for it.")
            } else {
                tr!("What nearly every service wants.")
            }
            .into(),
        );
        choose(
            Advised::AudioBitrate,
            if s.audio >= 160 {
                tr!("Good for speech, games and music.")
            } else {
                tr!("Leaves the picture more of your upload.")
            }
            .into(),
        );
    }
    let little_space = pc.free_disk.is_some_and(|free| free < LITTLE_SPACE);
    let quality = match (little_space, pc.nvenc) {
        (true, _) => 24,
        (false, true) => 20,
        (false, false) => 22,
    };
    if facts.purpose.records() {
        choose(
            Advised::RecordingQuality,
            if little_space {
                tr!("Smaller files, as your recording drive is nearly full.")
            } else if pc.nvenc {
                tr!("Looks almost like the original at a sensible file size.")
            } else {
                tr!("Looks good without wearing out the processor.")
            }
            .into(),
        );
    }

    Recommendation {
        purpose: facts.purpose,
        video: VideoProfile {
            base_width: canvas.0,
            base_height: canvas.1,
            output_width: size.0,
            output_height: size.1,
            fps,
        },
        nvenc: pc.nvenc,
        video_kbps,
        audio_kbps,
        keyframe_secs,
        quality,
        choices,
    }
}

struct StreamSize {
    size: (u32, u32),
    fps: u32,
    kbps: u32,
    audio: u32,
    why: String,
    bitrate_why: String,
}

/// The best picture that upload, service and PC allow together.
fn stream_size(facts: &Facts, canvas: (u32, u32), smooth: bool) -> StreamSize {
    let pc = &facts.pc;
    let upload = facts.upload_kbps.unwrap_or(ASSUMED_UPLOAD);
    let share =
        (u64::from(upload) * u64::from(UPLOAD_SHARE) / 100) as u32 / facts.destinations.max(1);
    let audio = match share {
        2000.. => 160,
        1000.. => 128,
        _ => 96,
    }
    .min(facts.recommended.max_audio_kbps.unwrap_or(u32::MAX))
    .max(32);
    let budget = share.saturating_sub(audio);
    let service = facts.recommended.max_video_kbps.unwrap_or(CAREFUL_MAX);
    let max_fps = facts.limits.max_fps.unwrap_or(u32::MAX);
    let short = canvas.0.min(canvas.1);

    // What the bitrate at a size is held to by the service.
    let allowed = |size, fps| service.min(facts.limits.max_kbps(size, fps).unwrap_or(u32::MAX));
    let listed = |size: (u32, u32)| {
        let sizes = &facts.limits.resolutions;
        sizes.is_empty() || sizes.contains(&size) || sizes.contains(&(size.1, size.0))
    };
    // A canvas of an unusual shape is never in a service's list; it then
    // only has to be no larger than what is.
    let strict = STEPS.iter().any(|s| listed(scaled(canvas, s.short)));
    let takes = |size: (u32, u32)| {
        if strict {
            return listed(size);
        }
        (facts.limits.resolutions.iter())
            .any(|&(w, h)| size.0.max(size.1) <= w.max(h) && size.0.min(size.1) <= w.min(h))
    };
    // A canvas between two steps counts as the larger one.
    let fits_canvas = |s: &Step| {
        let below = (STEPS.iter().map(|o| o.short))
            .filter(|&o| o < s.short)
            .max()
            .unwrap_or(0);
        s.short <= short || below < short
    };
    let candidates: Vec<&Step> = (STEPS.iter())
        .filter(|s| fits_canvas(s) && takes(scaled(canvas, s.short)))
        .filter(|s| s.fps <= 30 || (smooth && s.fps <= max_fps))
        .collect();
    let encodes = |s: &&&Step| pc.nvenc || cpu_manages(pc.cpu_threads, s.short, s.fps);
    let affordable = |s: &&&Step| budget.min(allowed(scaled(canvas, s.short), s.fps)) >= s.needs;
    let pick = (candidates.iter())
        .filter(encodes)
        .find(affordable)
        // Too little for any of them: the smallest.
        .or_else(|| candidates.last())
        .copied()
        .unwrap_or(&STEPS[5]);

    let size = scaled(canvas, pick.short);
    let fps = pick.fps.min(max_fps).max(1);
    let limit = allowed(size, fps);
    let kbps = budget.min(limit).min(pick.enough);
    // In round numbers, but never above a limit.
    let kbps = (kbps / 100 * 100).clamp(100, 100_000);

    let best = candidates.first().is_some_and(|b| std::ptr::eq(*b, pick));
    let by_upload = (candidates.iter().filter(encodes))
        .any(|s| s.needs > budget && allowed(scaled(canvas, s.short), s.fps) >= s.needs);
    let by_pc = !pc.nvenc && !cpu_manages(pc.cpu_threads, 1080, 60);
    let why = if best {
        tr!("The best that streams well and that your PC can do.")
    } else if by_upload && facts.upload_kbps.is_none() {
        tr!("A safe size, as the upload isn't measured.")
    } else if by_upload {
        tr!("The sharpest picture your upload can carry well.")
    } else if by_pc {
        tr!("What your processor can encode next to a game.")
    } else {
        tr!("The best the service's limits allow.")
    };
    let bitrate_why = if kbps + 100 > budget {
        match (facts.upload_kbps, facts.destinations) {
            (None, _) => tr!("A safe rate, as the upload isn't measured.").into(),
            (Some(_), 0 | 1) => tr!(
                "About {0} % of your upload, so there is room for the game and dips.",
                UPLOAD_SHARE
            ),
            (Some(_), n) => tr!(
                "About {0} % of your upload, shared by {1} destinations.",
                UPLOAD_SHARE,
                n
            ),
        }
    } else if kbps + 100 > limit && facts.recommended.max_video_kbps.is_some() {
        tr!("The most the service takes at this size.").into()
    } else {
        tr!("Enough for this size; your upload has room to spare.").into()
    };
    StreamSize {
        size,
        fps,
        kbps,
        audio,
        why: why.into(),
        bitrate_why,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SizeLimit;

    fn gaming_pc() -> PcInfo {
        PcInfo {
            nvenc: true,
            cpu_threads: 16,
            monitor: Some((1920, 1080, Some(144))),
            free_disk: Some(500_000_000_000),
            ..PcInfo::default()
        }
    }

    fn twitch(upload: Option<u32>) -> Facts {
        Facts {
            upload_kbps: upload,
            pc: gaming_pc(),
            recommended: Recommended {
                keyframe_secs: Some(2),
                max_video_kbps: Some(6000),
                max_audio_kbps: Some(320),
            },
            ..Facts::default()
        }
    }

    /// Height, fps, video and audio bitrate.
    fn short(facts: &Facts) -> (u32, u32, u32, u32) {
        let r = recommend(facts);
        (
            r.video.output_height,
            r.video.fps,
            r.video_kbps,
            r.audio_kbps,
        )
    }

    #[test]
    fn a_stream_leaves_room_in_the_upload() {
        for (upload, want) in [
            (50_000, (1080, 60, 6000, 160)),
            (9000, (1080, 60, 6000, 160)),
            (8000, (720, 60, 5600, 160)),
            (6000, (720, 60, 4100, 160)),
            (5000, (720, 30, 3400, 160)),
            (3000, (480, 30, 2000, 160)),
            (1500, (360, 30, 900, 128)),
            (500, (360, 30, 200, 96)),
        ] {
            let got = short(&twitch(Some(upload)));
            assert_eq!(got, want, "{upload}");
            assert!(got.2 + got.3 <= upload * 75 / 100, "{upload}");
        }
    }

    #[test]
    fn never_too_much_whatever_the_facts() {
        for upload in [0, 1, 150, 700, 2500, 6500, 20_000, u32::MAX] {
            for destinations in [0, 1, 2, 5] {
                for threads in [1, 8, 16, 64] {
                    for canvas in [
                        None,
                        Some((1080, 1920)),
                        Some((3440, 1440)),
                        Some((640, 360)),
                    ] {
                        let mut facts = twitch(Some(upload));
                        facts.destinations = destinations;
                        facts.pc.cpu_threads = threads;
                        facts.pc.nvenc = threads == 8;
                        facts.canvas = canvas;
                        let r = recommend(&facts);
                        assert!(r.video_kbps <= 6000, "{facts:?}");
                        let mut profile = Profile::default();
                        r.apply(&mut profile);
                        profile
                            .validate()
                            .unwrap_or_else(|e| panic!("{e}: {facts:?}"));
                        assert!(!facts.recommended.is_exceeded_by(&profile.encoder));
                        assert!(r.choices.iter().all(|c| !c.why.is_empty()));
                    }
                }
            }
        }
    }

    #[test]
    fn without_a_measurement_it_stays_safe() {
        assert_eq!(short(&twitch(None)), (720, 60, 4500, 160));
        let choices = recommend(&twitch(None)).choices;
        let picture = choices.iter().find(|c| c.setting == Advised::Picture);
        assert_eq!(
            picture.unwrap().why,
            "A safe size, as the upload isn't measured."
        );
    }

    #[test]
    fn destinations_share_the_upload() {
        let mut facts = twitch(Some(18_000));
        assert_eq!(short(&facts).2, 6000);
        facts.destinations = 2;
        assert_eq!(short(&facts), (1080, 60, 6000, 160));
        facts.destinations = 3;
        assert_eq!(short(&facts), (720, 60, 4100, 160));
    }

    #[test]
    fn the_services_limits_count() {
        // Fast line, a service that takes little.
        let mut facts = twitch(Some(100_000));
        facts.recommended.max_video_kbps = Some(4000);
        facts.recommended.max_audio_kbps = Some(128);
        facts.recommended.keyframe_secs = Some(4);
        assert_eq!(short(&facts), (720, 60, 4000, 128));
        assert_eq!(recommend(&facts).keyframe_secs, 4);
        // One that takes a lot gets what the picture needs, not all of it.
        facts.recommended.max_video_kbps = Some(51_000);
        assert_eq!(short(&facts), (1080, 60, 12_000, 128));
        // One that doesn't say: careful.
        facts.recommended = Recommended::default();
        assert_eq!(short(&facts), (1080, 60, 6000, 160));
        assert_eq!(recommend(&facts).keyframe_secs, 2);

        let mut facts = twitch(Some(100_000));
        facts.limits.max_fps = Some(30);
        assert_eq!(short(&facts), (1080, 30, 6000, 160));
        facts.limits.max_fps = Some(25);
        assert_eq!(short(&facts).1, 25);
        facts.limits = ServiceLimits {
            resolutions: vec![(1280, 720), (854, 480)],
            ..ServiceLimits::default()
        };
        assert_eq!(short(&facts), (720, 60, 6000, 160));
        // An ultrawide canvas isn't in the list, but must not be larger.
        facts.canvas = Some((3440, 1440));
        assert_eq!(recommend(&facts).video.output_height, 480);
        facts.canvas = None;
        facts.limits = ServiceLimits {
            bitrates: vec![SizeLimit {
                size: (1920, 1080),
                fps: 60,
                max_kbps: 5000,
            }],
            ..ServiceLimits::default()
        };
        // 1080p60 would be starved, so 720p60.
        assert_eq!(short(&facts), (720, 60, 6000, 160));
    }

    #[test]
    fn a_processor_that_encodes_gets_less_to_do() {
        let mut facts = twitch(Some(50_000));
        facts.pc.nvenc = false;
        for (threads, want) in [
            (32, (1080, 60)),
            (16, (720, 60)),
            (8, (720, 30)),
            (4, (480, 30)),
        ] {
            facts.pc.cpu_threads = threads;
            let r = recommend(&facts);
            assert_eq!((r.video.output_height, r.video.fps), want, "{threads}");
            let mut profile = Profile::default();
            r.apply(&mut profile);
            assert_eq!(Advised::Encoder.value(&profile, r.nvenc), "x264");
        }
    }

    #[test]
    fn the_monitor_decides_how_smooth() {
        let mut facts = twitch(Some(50_000));
        facts.pc.monitor = Some((1920, 1080, Some(59)));
        assert_eq!(short(&facts).1, 60);
        facts.pc.monitor = Some((1920, 1080, Some(30)));
        assert_eq!(short(&facts), (1080, 30, 6000, 160));
        facts.pc.monitor = None;
        assert_eq!(short(&facts).1, 60);
    }

    #[test]
    fn a_fresh_install_gets_a_canvas_that_fits() {
        let canvas = |w, h| canvas_for(Some((w, h, None)));
        assert_eq!(canvas(1920, 1080), (1920, 1080));
        assert_eq!(canvas(2560, 1440), (2560, 1440));
        assert_eq!(canvas(3840, 2160), (1920, 1080));
        assert_eq!(canvas(3440, 1440), (1920, 1080));
        assert_eq!(canvas(2560, 1600), (1920, 1080));
        assert_eq!(canvas(1366, 768), (1280, 720));
        assert_eq!(canvas(1080, 1920), (1920, 1080));
        assert_eq!(canvas_for(None), (1920, 1080));
        // An existing one stays, and the output keeps its shape.
        let mut facts = twitch(Some(50_000));
        facts.canvas = Some((1080, 1920));
        let video = recommend(&facts).video;
        assert_eq!((video.base_width, video.base_height), (1080, 1920));
        assert_eq!((video.output_width, video.output_height), (1080, 1920));
        facts.canvas = Some((2560, 1440));
        let video = recommend(&facts).video;
        assert_eq!((video.output_width, video.output_height), (1920, 1080));
    }

    #[test]
    fn recording_only_leaves_the_stream_settings_alone() {
        let mut facts = twitch(None);
        facts.purpose = Purpose::Record;
        facts.pc.monitor = Some((2560, 1440, Some(165)));
        let mut profile = Profile::default();
        profile.encoder.video_bitrate_kbps = 3333;
        profile.recording.quality = 30;
        let r = recommend(&facts);
        r.apply(&mut profile);
        assert_eq!((profile.video.output_width, profile.video.fps), (2560, 60));
        assert_eq!(profile.encoder.video_bitrate_kbps, 3333);
        assert_eq!(profile.recording.quality, 20);
        let covers = |setting| r.choices.iter().any(|c| c.setting == setting);
        assert!(covers(Advised::RecordingQuality) && !covers(Advised::VideoBitrate));
        // Little space: smaller files.
        facts.pc.free_disk = Some(20_000_000_000);
        assert_eq!(recommend(&facts).quality, 24);
        // Without NVENC the processor sets the size.
        facts.pc.nvenc = false;
        assert_eq!(recommend(&facts).video.output_height, 720);
    }

    #[test]
    fn the_encoder_only_changes_if_another_one_runs() {
        let after = |before, nvenc| {
            let mut facts = twitch(None);
            facts.pc.nvenc = nvenc;
            let mut profile = Profile::default();
            profile.encoder.video = before;
            recommend(&facts).apply(&mut profile);
            profile.encoder.video
        };
        use VideoEncoder as E;
        assert_eq!(after(E::X264, true), E::Auto);
        assert_eq!(after(E::Nvenc, true), E::Nvenc);
        assert_eq!(after(E::Auto, true), E::Auto);
        assert_eq!(after(E::X264, false), E::X264);
        assert_eq!(after(E::Auto, false), E::Auto);
    }

    #[test]
    fn a_virtual_camera_only_needs_a_picture() {
        let mut facts = twitch(None);
        facts.purpose = Purpose::VirtualCamera;
        facts.pc.monitor = Some((2560, 1440, Some(165)));
        let r = recommend(&facts);
        assert_eq!((r.video.output_height, r.video.fps), (1080, 30));
        assert_eq!(r.choices.len(), 2);
        let mut profile = Profile::default();
        profile.encoder.video_bitrate_kbps = 3333;
        profile.recording.quality = 30;
        r.apply(&mut profile);
        assert_eq!(profile.encoder.video_bitrate_kbps, 3333);
        assert_eq!(profile.recording.quality, 30);
    }
}
