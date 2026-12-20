//! The built-in alert sound (`docs/concept.md` §5.7): a short two-tone
//! chime that Onyxcast synthesises itself, so alerts make a sound out of
//! the box without shipping (or licensing) an audio file. libobs plays
//! files, so the chime is written once as a WAV file into the app folder
//! (`%APPDATA%\Onyxcast\sounds\default-alert.wav`) and written again when
//! it is missing or changed.

use std::f32::consts::TAU;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Samples a second: libobs' own rate, so nothing is resampled.
pub const CHIME_SAMPLE_RATE: u32 = 48_000;
/// The chime's length in seconds.
const LENGTH: f32 = 0.9;
/// The loudest sample, as a fraction of full scale (about −4 dBFS): loud
/// enough next to game audio, with headroom so it never clips.
const PEAK: f32 = 0.6;
/// The two notes, A5 then E6 (a fifth up), and when each starts.
const NOTES: [(f32, f32); 2] = [(880.0, 0.0), (1318.51, 0.16)];

/// The chime as mono 16-bit samples.
fn samples() -> Vec<i16> {
    let count = (LENGTH * CHIME_SAMPLE_RATE as f32) as usize;
    let rate = CHIME_SAMPLE_RATE as f32;
    let mut mix: Vec<f32> = (0..count)
        .map(|i| {
            let t = i as f32 / rate;
            NOTES
                .iter()
                .map(|&(freq, start)| bell(freq, t - start))
                .sum()
        })
        .collect();
    // A short fade at the very end, so the file stops at silence.
    let fade = (0.03 * rate) as usize;
    for (k, sample) in mix.iter_mut().rev().take(fade).enumerate() {
        *sample *= k as f32 / fade as f32;
    }
    let loudest = mix.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    let gain = if loudest > 0.0 { PEAK / loudest } else { 0.0 };
    mix.iter()
        .map(|s| (s * gain * i16::MAX as f32).round() as i16)
        .collect()
}

/// One soft bell note `t` seconds after it starts (0 before): a sine with
/// a quieter octave, a quick attack and a long fall.
fn bell(freq: f32, t: f32) -> f32 {
    if t < 0.0 {
        return 0.0;
    }
    let attack = (t / 0.008).min(1.0);
    let envelope = attack * (-t / 0.22).exp();
    let tone = (TAU * freq * t).sin() + 0.25 * (TAU * 2.0 * freq * t).sin() * (-t / 0.08).exp();
    envelope * tone
}

/// A mono 16-bit PCM WAV file of `samples`.
fn wav(samples: &[i16], rate: u32) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes()); // bytes a second
    out.extend_from_slice(&2u16.to_le_bytes()); // bytes a frame
    out.extend_from_slice(&16u16.to_le_bytes()); // bits a sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// The chime as the bytes of a WAV file.
pub fn chime_wav() -> Vec<u8> {
    wav(&samples(), CHIME_SAMPLE_RATE)
}

/// Writes the chime to `path` unless it is already there unchanged.
pub fn write_chime(path: &Path) -> io::Result<()> {
    let wanted = chime_wav();
    if std::fs::read(path).is_ok_and(|have| have == wanted) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Written beside it and moved in place, so a half-written file is
    // never played.
    let part = path.with_extension("wav.part");
    std::fs::write(&part, &wanted)?;
    std::fs::rename(&part, path)
}

/// The built-in alert sound's file, written when needed; `None` (logged)
/// if it cannot be written. The file is checked once a run and looked for
/// on every call after that.
pub fn default_alert_sound() -> Option<PathBuf> {
    static CHECKED: Mutex<Option<PathBuf>> = Mutex::new(None);
    let mut checked = CHECKED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(path) = checked.as_ref().filter(|p| p.is_file()) {
        return Some(path.clone());
    }
    let path = crate::app_dir()?.join("sounds").join("default-alert.wav");
    match write_chime(&path) {
        Ok(()) => {
            *checked = Some(path.clone());
            Some(path)
        }
        Err(err) => {
            log::warn!("cannot write the alert chime {}: {err}", path.display());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u32_at(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    fn u16_at(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
    }

    #[test]
    fn the_chime_is_a_valid_wav() {
        let bytes = chime_wav();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(u32_at(&bytes, 4) as usize, bytes.len() - 8);
        assert_eq!(&bytes[8..16], b"WAVEfmt ");
        assert_eq!(u32_at(&bytes, 16), 16);
        assert_eq!(u16_at(&bytes, 20), 1, "PCM");
        assert_eq!(u16_at(&bytes, 22), 1, "mono");
        assert_eq!(u32_at(&bytes, 24), CHIME_SAMPLE_RATE);
        assert_eq!(u32_at(&bytes, 28), CHIME_SAMPLE_RATE * 2);
        assert_eq!(u16_at(&bytes, 32), 2);
        assert_eq!(u16_at(&bytes, 34), 16);
        assert_eq!(&bytes[36..40], b"data");
        let data = u32_at(&bytes, 40) as usize;
        assert_eq!(data, bytes.len() - 44);

        // Between 0.6 and 1 second long.
        let seconds = data as f32 / 2.0 / CHIME_SAMPLE_RATE as f32;
        assert!((0.6..=1.0).contains(&seconds), "{seconds} s");
    }

    #[test]
    fn the_chime_is_audible_and_never_clips() {
        let samples = samples();
        let loudest = samples.iter().map(|s| s.unsigned_abs()).max().unwrap();
        let full = f32::from(i16::MAX);
        let loudest = f32::from(loudest);
        assert!(loudest < full * 0.9, "too loud: {loudest}");
        assert!(loudest > full * 0.5, "too quiet: {loudest}");
        // Starts and ends at silence: no click.
        assert!(samples[0].unsigned_abs() < 100);
        assert_eq!(*samples.last().unwrap(), 0);
        // Both notes sound: the second half is not silent.
        let late = &samples[samples.len() / 2..];
        assert!(
            late.iter()
                .any(|s| f32::from(s.unsigned_abs()) > full * 0.02)
        );
        // The same every time, so the file on disk can be compared.
        assert_eq!(chime_wav(), chime_wav());
    }

    #[test]
    fn a_missing_or_damaged_file_is_written_again() {
        let dir = std::env::temp_dir().join(format!("onyxcast-chime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("sounds").join("default-alert.wav");
        write_chime(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), chime_wav());
        std::fs::write(&path, b"RIFF broken").unwrap();
        write_chime(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), chime_wav());
        assert!(!path.with_extension("wav.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
