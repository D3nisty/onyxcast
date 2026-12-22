//! The upload test, and what the PC has (`docs/concept.md` §5.28).

use std::time::{Duration, Instant};

use onyxcast_i18n::tr;
use onyxcast_obs::UploadTest;

use super::{Engine, NVENC, STOP_TIMEOUT, stop_reason};
use crate::bandwidth::{BANDWIDTH_TEST_KBPS, BandwidthTest, BandwidthTestState as State};
use crate::{Event, PcInfo, profile};

/// How long a server may take to answer before the next one is tried.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
/// Left out of the result: the start fills buffers on the way, which looks
/// faster than the line is.
const WARM_UP: Duration = Duration::from_secs(3);
const MEASURE: Duration = Duration::from_secs(10);

/// The test under way, and what is left of earlier ones.
#[derive(Default)]
pub(super) struct Run {
    active: Option<Active>,
    /// Told to stop. libobs waits for a connection attempt first, so they
    /// are only let go once they are through.
    leaving: Vec<(UploadTest, Instant)>,
}

struct Active {
    test: BandwidthTest,
    /// Which of the test's servers it is at.
    server: usize,
    upload: UploadTest,
    started: Instant,
    /// When the first bytes went out.
    sending: Option<Instant>,
    /// When measuring began, and the bytes sent until then.
    measuring: Option<(Instant, u64)>,
}

impl Active {
    fn server_name(&self) -> String {
        self.test.servers()[self.server].name.clone()
    }
}

/// The average rate in kbit/s.
fn rate(bytes: u64, time: Duration) -> u32 {
    let secs = time.as_secs_f64();
    if secs <= 0.0 {
        return 0;
    }
    (bytes as f64 * 8.0 / 1000.0 / secs) as u32
}

/// What a measured rate says. Sending can't be faster than the test, and
/// a little less than all of it is only the clock.
fn result(kbps: u32) -> u32 {
    if kbps >= BANDWIDTH_TEST_KBPS / 100 * 95 {
        BANDWIDTH_TEST_KBPS
    } else {
        kbps
    }
}

impl Engine<'_> {
    pub(super) fn start_bandwidth_test(&mut self, test: BandwidthTest) {
        if self.stream.is_some() || self.recording.is_some() || self.replay_active() {
            let why = tr!("The upload test can't run while streaming or recording.");
            return self.emit(Event::BandwidthTest(State::Failed(why.into())));
        }
        if self.bandwidth.as_ref().is_some_and(|r| r.active.is_some()) {
            return;
        }
        self.try_server(test, 0);
    }

    /// Connects to the test's server number `server`, or the first one after
    /// it that takes a start.
    fn try_server(&mut self, test: BandwidthTest, server: usize) {
        let Some(target) = test.servers().get(server) else {
            let why = tr!("None of the servers could be reached. Check your connection.");
            return self.end_with(State::Failed(why.into()));
        };
        // Numbered: the address is no secret, but nor is it needed.
        log::info!(
            "upload test: server {} of {}",
            server + 1,
            test.servers().len()
        );
        let name = target.name.clone();
        let upload = (self.ctx)
            .create_upload_test(&target.url, test.key(), BANDWIDTH_TEST_KBPS)
            .and_then(|upload| upload.output().start().map(|()| upload));
        let upload = match upload {
            Ok(upload) => upload,
            Err(err) => {
                log::warn!("the upload test did not start: {err}");
                let why = tr!("The upload test could not start.");
                return self.end_with(State::Failed(why.into()));
            }
        };
        self.bandwidth.get_or_insert_default().active = Some(Active {
            test,
            server,
            upload,
            started: Instant::now(),
            sending: None,
            measuring: None,
        });
        self.emit(Event::BandwidthTest(State::Connecting { server: name }));
    }

    pub(super) fn cancel_bandwidth_test(&mut self) {
        if self.bandwidth.as_ref().is_some_and(|r| r.active.is_some()) {
            log::info!("upload test cancelled");
            self.end_with(State::Cancelled);
        }
    }

    /// Stops the test at once and says how it went.
    fn end_with(&mut self, state: State) {
        self.let_go();
        if let State::Done { kbps, .. } = state {
            log::info!("upload test: {kbps} kbit/s");
        }
        self.emit(Event::BandwidthTest(state));
    }

    fn let_go(&mut self) {
        if let Some(run) = &mut self.bandwidth
            && let Some(mut active) = run.active.take()
        {
            active.upload.output_mut().force_stop_in_background();
            run.leaving.push((active.upload, Instant::now()));
        }
    }

    pub(super) fn poll_bandwidth_test(&mut self) {
        let Some(run) = &mut self.bandwidth else {
            return;
        };
        run.leaving.retain(|(upload, since)| {
            let output = upload.output();
            let gone = output.try_stopped().is_some() || since.elapsed() > STOP_TIMEOUT;
            output.is_stopping_in_background() || !(gone || !output.is_active())
        });
        let Some(active) = &mut run.active else {
            if run.leaving.is_empty() {
                self.bandwidth = None;
                // New video settings had to wait.
                self.apply_video();
            }
            return;
        };

        let output = active.upload.output();
        if let Some(stop) = output.try_stopped() {
            // Without libobs' own words: they may quote what it was sent.
            let why = stop_reason(stop.code, None);
            log::warn!("the upload test's connection ended: {why}");
            // It couldn't connect: another server may.
            if active.sending.is_none() && matches!(stop.code, -1 | -2) {
                return self.next_server();
            }
            return self.end_with(State::Failed(tr!("The upload test stopped: {0}", why)));
        }
        let bytes = output.stats().total_bytes;
        let Some(sending) = active.sending else {
            if bytes > 0 && output.is_active() {
                active.sending = Some(Instant::now());
            } else if active.started.elapsed() > CONNECT_TIMEOUT {
                log::warn!("the upload test's server does not answer");
                self.next_server();
            }
            return;
        };
        let warm = sending.elapsed() >= WARM_UP;
        if warm && active.measuring.is_none() {
            active.measuring = Some((Instant::now(), bytes));
        }
        let kbps = active.measuring.map_or(0, |(since, before)| {
            result(rate(bytes.saturating_sub(before), since.elapsed()))
        });
        let server = active.server_name();
        if (active.measuring).is_some_and(|(since, _)| since.elapsed() >= MEASURE) {
            return self.end_with(State::Done { server, kbps });
        }
        let progress = sending.elapsed().as_secs_f32() / (WARM_UP + MEASURE).as_secs_f32();
        self.emit(Event::BandwidthTest(State::Running {
            server,
            progress: progress.clamp(0.0, 1.0),
            kbps,
        }));
    }

    fn next_server(&mut self) {
        let Some(active) = self.bandwidth.as_ref().and_then(|r| r.active.as_ref()) else {
            return;
        };
        let (test, server) = (active.test.clone(), active.server + 1);
        self.let_go();
        self.try_server(test, server);
    }

    /// Before shutting down.
    pub(super) fn end_bandwidth_test(&mut self) {
        self.let_go();
        for (upload, _) in self.bandwidth.take().into_iter().flat_map(|r| r.leaving) {
            if upload.output().wait_stopped(STOP_TIMEOUT).is_none() {
                log::warn!("the upload test did not stop within {STOP_TIMEOUT:?}");
            }
        }
    }

    pub(super) fn pc_info(&self) -> PcInfo {
        let encoders = self.ctx.encoder_types();
        // Not the ones that run on the processor.
        let hardware = |codec: &str| {
            (encoders.iter()).any(|id| {
                id.contains(codec) && ["nvenc", "amf", "qsv"].iter().any(|h| id.contains(h))
            })
        };
        let monitor = onyxcast_obs::monitors().into_iter().next().map(|m| {
            let (left, top, right, bottom) = m.rect;
            (
                right.abs_diff(left),
                bottom.abs_diff(top),
                onyxcast_obs::refresh_rate(&m.device),
            )
        });
        // The folder itself may not exist yet.
        let folder = profile::recordings_dir(&self.profile, &self.fallback_recordings_dir);
        let free = (folder.ancestors().find(|f| f.is_dir())).map(onyxcast_obs::free_disk_space);
        // Windows lists a card once more for each virtual display on it.
        let mut graphics = self.ctx.graphics_cards();
        let mut seen = std::collections::HashSet::new();
        graphics.retain(|name| seen.insert(name.clone()));
        PcInfo {
            graphics,
            nvenc: self.nvenc && encoders.iter().any(|id| id == NVENC),
            hevc: hardware("hevc") || hardware("h265"),
            av1: hardware("av1"),
            cpu: onyxcast_obs::cpu_name(),
            cpu_threads: std::thread::available_parallelism().map_or(1, usize::from),
            monitor,
            free_disk: free.filter(|&bytes| bytes > 0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates() {
        assert_eq!(rate(1_250_000, Duration::from_secs(1)), 10_000);
        assert_eq!(rate(1_250_000, Duration::from_secs(10)), 1000);
        assert_eq!(rate(5, Duration::ZERO), 0);
        assert_eq!(result(4321), 4321);
        assert_eq!(result(9600), BANDWIDTH_TEST_KBPS);
        assert_eq!(result(10_300), BANDWIDTH_TEST_KBPS);
    }
}
