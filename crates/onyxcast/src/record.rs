//! `onyxcast record`: the phase 1 headless proof of concept.
//!
//! Starts libobs, loads the engine plugins, builds a scene with one capture
//! source, records it to MKV and shuts down cleanly, reporting leaks.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use onyxcast_obs::{
    AudioSettings, Context, Data, RuntimePaths, StartupOptions, VideoSettings,
    outstanding_allocations,
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const NVENC: &str = "obs_nvenc_h264_tex";
const X264: &str = "obs_x264";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncoderChoice {
    Auto,
    Nvenc,
    X264,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceChoice {
    Monitor,
    Game,
}

#[derive(Debug, Clone)]
pub struct Options {
    pub seconds: u64,
    pub output: PathBuf,
    pub encoder: EncoderChoice,
    pub source: SourceChoice,
    pub audio: bool,
}

impl Options {
    pub fn parse(args: &[String]) -> Result<Self> {
        let mut opts = Options {
            seconds: 10,
            output: default_output(),
            encoder: EncoderChoice::Auto,
            source: SourceChoice::Monitor,
            audio: true,
        };
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            let mut value = || it.next().ok_or_else(|| format!("{arg} needs a value"));
            match arg.as_str() {
                "--seconds" => opts.seconds = value()?.parse()?,
                "--output" => opts.output = PathBuf::from(value()?),
                "--encoder" => {
                    opts.encoder = match value()?.as_str() {
                        "auto" => EncoderChoice::Auto,
                        "nvenc" => EncoderChoice::Nvenc,
                        "x264" => EncoderChoice::X264,
                        other => return Err(format!("unknown encoder `{other}`").into()),
                    }
                }
                "--source" => {
                    opts.source = match value()?.as_str() {
                        "monitor" => SourceChoice::Monitor,
                        "game" => SourceChoice::Game,
                        other => return Err(format!("unknown source `{other}`").into()),
                    }
                }
                "--no-audio" => opts.audio = false,
                other => return Err(format!("unknown option `{other}`").into()),
            }
        }
        if opts.seconds == 0 {
            return Err("--seconds must be at least 1".into());
        }
        Ok(opts)
    }
}

/// `monitor_capture` starts with no display selected. Picks the primary
/// display: the one at virtual position 0,0 (labels look like
/// `"MSI G321CQP: 2560x1440 @ 0,0 (Primary Monitor)"`; the suffix is localised,
/// the position is not).
fn select_primary_monitor(capture: &onyxcast_obs::Source) -> Result<()> {
    let displays: Vec<_> = capture
        .list_items("monitor_id")
        .into_iter()
        .filter(|item| item.value != "DUMMY" && !item.value.is_empty())
        .collect();
    let primary = displays
        .iter()
        .find(|item| item.label.contains(" @ 0,0"))
        .or_else(|| displays.first())
        .ok_or("no display found to capture")?;
    println!("display: {}", primary.label);
    capture.update(&Data::new().set_string("monitor_id", &primary.value));
    Ok(())
}

fn default_output() -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let videos = std::env::var_os("USERPROFILE")
        .map(|home| PathBuf::from(home).join("Videos"))
        .filter(|dir| dir.is_dir())
        .unwrap_or_else(|| PathBuf::from("."));
    videos.join(format!("onyxcast-{secs}.mkv"))
}

pub fn run(opts: &Options) -> Result<()> {
    let runtime = RuntimePaths::detect();
    if !runtime.is_complete() {
        return Err(format!(
            "libobs runtime not found at {} (run `cargo xtask fetch-obs`)",
            runtime.bin_dir.display()
        )
        .into());
    }
    let output_path = std::path::absolute(&opts.output)?;

    let started = Instant::now();
    let ctx = Context::startup(StartupOptions {
        module_config_dir: std::env::var_os("APPDATA")
            .map(|d| PathBuf::from(d).join("Onyxcast").join("plugin_config")),
        ..StartupOptions::new(runtime.clone())
    })?;
    let video = VideoSettings::default();
    ctx.reset_audio(&AudioSettings::default())?;
    ctx.reset_video(&video)?;

    let report = ctx.load_modules(&runtime, &[]);
    println!(
        "plugins: {} loaded, {} skipped (need the OBS frontend), {} failed",
        report.loaded.len(),
        report.skipped.len(),
        report.failed.len()
    );
    for (name, why) in &report.failed {
        println!("  failed: {name}: {why}");
    }
    println!("libobs ready in {} ms", started.elapsed().as_millis());

    // Scope every libobs object, so all are released before the core shuts down.
    {
        let (source_id, source_settings) = match opts.source {
            SourceChoice::Monitor => ("monitor_capture", Data::new()),
            SourceChoice::Game => (
                "game_capture",
                Data::new().set_string("capture_mode", "any_fullscreen"),
            ),
        };
        let capture = ctx.create_source(source_id, "Capture", &source_settings)?;
        if opts.source == SourceChoice::Monitor {
            select_primary_monitor(&capture)?;
        }
        let scene = ctx.create_scene("Scene")?;
        scene
            .add(&capture)?
            .fit_to(video.base_width, video.base_height);
        ctx.set_output_source(0, Some(&scene));

        let desktop_audio = if opts.audio {
            let src = ctx.create_source(
                "wasapi_output_capture",
                "Desktop Audio",
                &Data::new().set_string("device_id", "default"),
            )?;
            ctx.set_output_source(1, Some(&src));
            Some(src)
        } else {
            None
        };

        let encoder_id = match opts.encoder {
            EncoderChoice::Nvenc => NVENC,
            EncoderChoice::X264 => X264,
            EncoderChoice::Auto => {
                if ctx.encoder_types().iter().any(|id| id == NVENC) {
                    NVENC
                } else {
                    log::warn!("NVENC not available, falling back to x264");
                    X264
                }
            }
        };
        let video_settings = if encoder_id == NVENC {
            Data::new()
                .set_string("rate_control", "CQP")
                .set_int("cqp", 20)
                .set_string("preset", "p5")
        } else {
            Data::new()
                .set_string("rate_control", "CRF")
                .set_int("crf", 20)
                .set_string("preset", "veryfast")
        };
        let video_encoder = ctx.create_video_encoder(encoder_id, "Video", &video_settings)?;
        let audio_encoder = ctx.create_audio_encoder(
            "ffmpeg_aac",
            "Audio",
            &Data::new().set_int("bitrate", 192),
            0,
        )?;

        let path = output_path.to_string_lossy().replace('\\', "/");
        let output = ctx.create_output(
            "ffmpeg_muxer",
            "Recording",
            &Data::new().set_string("path", &path),
        )?;
        output.set_video_encoder(&video_encoder);
        output.set_audio_encoder(&audio_encoder, 0);

        println!(
            "recording {}s of {source_id} ({}x{} @ {} fps, {encoder_id}{}) to {}",
            opts.seconds,
            video.output_width,
            video.output_height,
            video.fps_num,
            if desktop_audio.is_some() {
                " + desktop audio"
            } else {
                ""
            },
            output_path.display()
        );
        output.start()?;

        let until = Instant::now() + Duration::from_secs(opts.seconds);
        while Instant::now() < until {
            if let Some(stop) = output.try_stopped() {
                return Err(format!(
                    "recording stopped early (code {}): {}",
                    stop.code,
                    stop.last_error.unwrap_or_default()
                )
                .into());
            }
            std::thread::sleep(Duration::from_millis(200));
        }

        let (w, h) = capture.size();
        if (w, h) == (0, 0) {
            log::warn!("{source_id} delivered no frames; the recording will be black");
        } else {
            println!("capture delivered {w}x{h} frames");
        }

        output.stop();
        let stop = output
            .wait_stopped(Duration::from_secs(15))
            .ok_or("output did not stop within 15 s")?;
        if !stop.is_success() {
            return Err(format!(
                "recording failed (code {}): {}",
                stop.code,
                stop.last_error.unwrap_or_default()
            )
            .into());
        }
    }

    drop(ctx);
    let leaks = outstanding_allocations();
    let size = std::fs::metadata(&output_path)
        .map(|m| m.len())
        .unwrap_or(0);
    println!(
        "done: {} ({:.1} MB), libobs shut down with {leaks} outstanding allocations",
        output_path.display(),
        size as f64 / 1_048_576.0
    );
    if size == 0 {
        return Err("the output file is empty".into());
    }
    if leaks != 0 {
        // A single leak on the very first run is expected: rtmp-services
        // leaks one allocation when it first fills its cache folder.
        log::warn!(
            "libobs leaked {leaks} allocation(s); 1 on the first run is a known rtmp-services issue, \
             anything else is a reference leak"
        );
    }
    Ok(())
}
