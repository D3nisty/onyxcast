//! The virtual camera: libobs' `virtualcam_output` shows the program (the
//! live scene) as a webcam. Windows must know the camera filter first,
//! which takes administrator rights once (`onyxcast_obs::install_virtual_camera`).

use std::sync::mpsc;
use std::time::Duration;

use onyxcast_i18n::tr;
use onyxcast_obs::{Data, install_virtual_camera, is_virtual_camera_installed};

use super::Engine;
use crate::{Event, VirtualCameraState};

/// win-dshow's output; it only offers it if the camera was installed
/// when the plugin loaded.
const OUTPUT: &str = "virtualcam_output";
const STOP_WAIT: Duration = Duration::from_secs(3);

impl Engine<'_> {
    pub(super) fn publish_virtual_camera(&self) {
        self.emit(Event::VirtualCamera(VirtualCameraState {
            installed: is_virtual_camera_installed(),
            restart_needed: !self.ctx.has_output_type(OUTPUT),
            installing: self.camera_install.is_some(),
            active: self.virtual_camera.is_some(),
        }));
    }

    pub(super) fn start_virtual_camera(&mut self) {
        if self.virtual_camera.is_some() {
            return;
        }
        if !is_virtual_camera_installed() {
            self.notice(tr!("Install the virtual camera first (Controls panel)"));
            self.publish_virtual_camera();
            return;
        }
        if !self.ctx.has_output_type(OUTPUT) {
            self.notice(tr!("Restart Onyxcast to use the virtual camera"));
            self.publish_virtual_camera();
            return;
        }
        let output = self
            .ctx
            .create_output(OUTPUT, "Virtual Camera", &Data::new())
            .and_then(|output| {
                output.use_main_media();
                output.start().map(|()| output)
            });
        match output {
            Ok(output) => {
                log::info!("virtual camera on");
                self.virtual_camera = Some(output);
            }
            Err(err) => self.notice(tr!("The virtual camera failed to start: {0}", err)),
        }
        self.publish_virtual_camera();
    }

    pub(super) fn stop_virtual_camera(&mut self) {
        let Some(output) = self.virtual_camera.take() else {
            return;
        };
        output.stop();
        if output.wait_stopped(STOP_WAIT).is_none() {
            log::warn!("the virtual camera did not stop within {STOP_WAIT:?}");
        }
        log::info!("virtual camera off");
        self.publish_virtual_camera();
        self.apply_video();
    }

    /// Registers the camera on a thread of its own: Windows' prompt for
    /// administrator rights waits for the user.
    pub(super) fn install_virtual_camera(&mut self) {
        if self.camera_install.is_some() {
            return;
        }
        if is_virtual_camera_installed() {
            self.publish_virtual_camera();
            return;
        }
        let (tx, rx) = mpsc::channel();
        let runtime = self.runtime.clone();
        let spawned = std::thread::Builder::new()
            .name("virtual camera install".into())
            .spawn(move || {
                let _ = tx.send(install_virtual_camera(&runtime).map_err(|e| e.to_string()));
            });
        match spawned {
            Ok(_) => {
                log::info!("registering the virtual camera");
                self.camera_install = Some(rx);
            }
            Err(err) => self.notice(tr!("Could not install the virtual camera: {0}", err)),
        }
        self.publish_virtual_camera();
    }

    pub(super) fn poll_camera_install(&mut self) {
        let Some(rx) = &self.camera_install else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(tr!("the installer stopped").into()),
        };
        self.camera_install = None;
        match result {
            Ok(()) => self.notice(tr!(
                "Virtual camera installed. Restart Onyxcast to start it; apps list it as \
                 “OBS Virtual Camera” (apps that were open may need a restart too)."
            )),
            Err(err) => self.notice(tr!("The virtual camera was not installed: {0}", err)),
        }
        self.publish_virtual_camera();
    }
}
