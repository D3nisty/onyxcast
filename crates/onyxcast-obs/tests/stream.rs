//! Phase 5 engine test: audio meters, mute and volume, a stream through a
//! service to a local UDP socket, a failed RTMP connection, the stream
//! delay setting, render and CPU stats. Needs a GPU, so it is ignored by default:
//!
//!     cargo test -p onyxcast-obs --test stream -- --ignored --nocapture
//!
//! libobs allows one core per process, so everything runs in one test.

#![cfg(any(windows, target_os = "macos"))]

use std::net::{TcpListener, UdpSocket};
use std::path::Path;
use std::time::{Duration, Instant};

use onyxcast_obs::{
    AudioSettings, Context, CpuUsage, Data, RuntimePaths, StartupOptions, VideoSettings, VolMeter,
    outstanding_allocations,
};

fn stage_helpers(runtime: &RuntimePaths) {
    // On macOS `RuntimePaths::dev` does that.
    if !cfg!(windows) {
        return;
    }
    let exe_dir = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    for helper in ["obs-ffmpeg-mux.exe", "obs-nvenc-test.exe"] {
        let target = exe_dir.join(helper);
        if !target.exists() {
            std::fs::copy(runtime.bin_dir.join(helper), &target).unwrap();
        }
    }
}

/// One second of a 440 Hz sine at half amplitude (-6 dBFS peak), 48 kHz
/// stereo 16-bit PCM.
fn write_sine_wav(path: &Path) {
    let rate = 48_000u32;
    let mut pcm = Vec::with_capacity(rate as usize * 4);
    for i in 0..rate {
        let t = i as f32 / rate as f32;
        let s = ((t * 440.0 * std::f32::consts::TAU).sin() * 0.5 * 32767.0) as i16;
        pcm.extend_from_slice(&s.to_le_bytes());
        pcm.extend_from_slice(&s.to_le_bytes());
    }
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&2u16.to_le_bytes()); // channels
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 4).to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    wav.extend_from_slice(&pcm);
    std::fs::write(path, wav).unwrap();
}

fn wait_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    done()
}

#[test]
#[ignore = "needs a GPU"]
fn meters_stream_and_stats() {
    let runtime = RuntimePaths::dev();
    stage_helpers(&runtime);
    let wav = std::env::temp_dir().join(format!("onyxcast-sine-{}.wav", std::process::id()));
    write_sine_wav(&wav);

    let options = StartupOptions::new(runtime.clone());
    let config = options.module_config_dir.clone().unwrap();
    let known_leaks = i64::from(!config.join("rtmp-services").join("services.json").exists());

    let mut cpu = CpuUsage::start().unwrap();
    let ctx = Context::startup(options).unwrap();
    ctx.reset_audio(&AudioSettings::default()).unwrap();
    ctx.reset_video(&VideoSettings {
        base_width: 640,
        base_height: 360,
        output_width: 640,
        output_height: 360,
        fps_num: 30,
        ..VideoSettings::default()
    })
    .unwrap();
    ctx.load_modules(&runtime, &[]);

    {
        // --- Meter, mute, volume -------------------------------------------
        let tone = ctx
            .create_source(
                "ffmpeg_source",
                "Tone",
                &Data::new()
                    .set_string("local_file", &wav.to_string_lossy().replace('\\', "/"))
                    .set_bool("looping", true)
                    .set_bool("is_local_file", true),
            )
            .unwrap();
        ctx.set_output_source(1, Some(&tone));
        let meter = VolMeter::new(&tone).unwrap();
        let levels = meter.levels();
        assert!(
            wait_until(Duration::from_secs(5), || levels.updates() > 20),
            "the meter got no audio"
        );
        std::thread::sleep(Duration::from_millis(300));
        let [left, right] = levels.get();
        println!("levels: {left:?} {right:?}");
        // A -6 dBFS sine: peak about -6 dB, RMS about -9 dB.
        assert!((-7.5..=-4.5).contains(&left.peak), "{left:?}");
        assert!((-10.5..=-7.5).contains(&left.magnitude), "{left:?}");
        assert!((left.peak - right.peak).abs() < 0.5);

        tone.set_volume(0.5);
        assert!((tone.volume() - 0.5).abs() < 1e-6);
        std::thread::sleep(Duration::from_millis(300));
        let quieter = levels.get()[0].peak;
        assert!((quieter - (left.peak - 6.02)).abs() < 1.0, "{quieter}");

        tone.set_muted(true);
        assert!(tone.is_muted());
        // Like OBS, the meter keeps measuring a muted source; the UI greys it out.
        std::thread::sleep(Duration::from_millis(300));
        assert!(levels.get()[0].peak > -20.0);
        tone.set_muted(false);

        // --- A scene to stream ---------------------------------------------
        let color = ctx
            .create_source(
                "color_source_v3",
                "Color",
                &Data::new()
                    .set_int("color", 0xFF3080FF)
                    .set_int("width", 640)
                    .set_int("height", 360),
            )
            .unwrap();
        let scene = ctx.create_scene("Scene").unwrap();
        scene.add(&color).unwrap().fit_to(640, 360);
        ctx.set_output_source(0, Some(&scene));

        let venc = ctx
            .create_video_encoder(
                "obs_x264",
                "Stream Video",
                &Data::new()
                    .set_string("rate_control", "CBR")
                    .set_int("bitrate", 1000)
                    .set_int("keyint_sec", 2)
                    .set_string("preset", "ultrafast"),
            )
            .unwrap();
        let aenc = ctx
            .create_audio_encoder(
                "ffmpeg_aac",
                "Stream Audio",
                &Data::new().set_int("bitrate", 128),
                0,
            )
            .unwrap();

        // --- MPEG-TS over UDP to a local socket ------------------------------
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let url = format!("udp://{}", socket.local_addr().unwrap());
        let service = ctx
            .create_service(
                "rtmp_custom",
                "UDP",
                &Data::new().set_string("server", &url),
            )
            .unwrap();
        let output = ctx
            .create_output("ffmpeg_mpegts_muxer", "Stream", &Data::new())
            .unwrap();
        output.set_video_encoder(&venc);
        output.set_audio_encoder(&aenc, 0);
        output.set_service(&service);
        output.set_reconnect(0, 0);
        output.start().unwrap();

        let mut received = 0usize;
        let mut buf = [0u8; 65536];
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(4) {
            if let Ok(n) = socket.recv(&mut buf) {
                received += n;
            }
        }
        let stats = output.stats();
        println!("udp: received {received} bytes, stats {stats:?}");
        assert!(output.is_active());
        assert!(received > 50_000, "received only {received} bytes");
        assert!(stats.total_frames > 30, "{stats:?}");
        assert_eq!(stats.dropped_frames, 0);
        assert!(!stats.reconnecting);
        output.stop();
        let stopped = output
            .wait_stopped(Duration::from_secs(10))
            .expect("stop signal");
        println!("udp stopped: {stopped:?}");

        // --- RTMP to a port that refuses the connection ----------------------
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        let rtmp_service = ctx
            .create_service(
                "rtmp_custom",
                "RTMP",
                &Data::new()
                    .set_string("server", &format!("rtmp://127.0.0.1:{port}/live"))
                    .set_string("key", "test"),
            )
            .unwrap();
        let rtmp = ctx
            .create_output("rtmp_output", "RTMP", &Data::new())
            .unwrap();
        rtmp.set_video_encoder(&venc);
        rtmp.set_audio_encoder(&aenc, 0);
        rtmp.set_service(&rtmp_service);
        rtmp.set_reconnect(0, 0);

        // --- Stream delay: set and read back before starting -----------------
        assert_eq!(rtmp.delay(), 0);
        rtmp.set_delay(20, true);
        assert_eq!(rtmp.delay(), 20);
        assert_eq!(rtmp.active_delay(), 0, "not running, so not delayed");
        assert_eq!(rtmp.stats().delay_secs, 0);
        rtmp.set_delay(0, false);
        assert_eq!(rtmp.delay(), 0);

        rtmp.start().unwrap();
        let failed = rtmp
            .wait_stopped(Duration::from_secs(10))
            .expect("stop signal");
        println!("rtmp failed: {failed:?}");
        assert_eq!(failed.code, -2, "expected OBS_OUTPUT_CONNECT_FAILED");
        assert!(!rtmp.is_active());

        // --- Stats -------------------------------------------------------------
        let render = ctx.render_stats();
        println!("render: {render:?}, cpu {:.1} %", cpu.query());
        assert!(render.active_fps > 20.0, "{render:?}");
        assert!(render.total_frames > 100);

        drop(meter);
        ctx.set_output_source(0, None);
        ctx.set_output_source(1, None);
    }
    drop(ctx);
    drop(cpu);
    let _ = std::fs::remove_file(&wav);
    assert_eq!(
        outstanding_allocations(),
        known_leaks,
        "libobs leaked memory"
    );
}
