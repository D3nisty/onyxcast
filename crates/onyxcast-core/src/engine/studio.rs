//! Studio mode: the preview shows the scene being edited (`current`) and a
//! second view shows what is live (`program`); a transition sends the
//! preview live. Outside studio mode both are the same scene.

use onyxcast_i18n::tr;
use onyxcast_obs::{AsSource, NativeWindow};

use super::{Engine, SceneEntry};

impl Engine<'_> {
    /// The scene the outputs show: the program in studio mode, otherwise
    /// the current scene.
    pub(super) fn live_scene(&self) -> Option<&SceneEntry> {
        let id = if self.studio {
            self.program
        } else {
            self.current
        };
        self.scenes.iter().find(|s| Some(s.id) == id)
    }

    /// The preview renders the current scene itself in studio mode, and the
    /// program (the main view) otherwise.
    pub(super) fn update_preview_source(&self) {
        if self.has_recording_view() {
            // `sync_selective` follows.
            return;
        }
        if let Some(preview) = &self.preview {
            let scene = (self.studio)
                .then(|| self.current_scene())
                .flatten()
                .map(|s| &s.scene as &dyn AsSource);
            preview.set_source(scene);
        }
    }

    pub(super) fn attach_program(&mut self, window: NativeWindow, width: u32, height: u32) {
        self.program_view = None;
        match self
            .ctx
            .create_display(window, width, height, self.preview_background)
        {
            Ok(display) => {
                display.set_enabled(self.program_enabled);
                self.program_view = Some(display);
            }
            Err(err) => self.notice(tr!("Program view unavailable: {0}", err)),
        }
    }

    pub(super) fn set_studio_mode(&mut self, on: bool) {
        if on == self.studio {
            return;
        }
        self.studio = on;
        if on {
            self.program = self.current;
            self.update_preview_source();
            self.publish_scenes();
        } else if let Some(live) = self.program.take() {
            // What is live stays live and becomes the scene being edited.
            self.switch_scene(live, false);
        } else {
            self.update_preview_source();
            self.publish_scenes();
        }
        log::info!("studio mode {}", if on { "on" } else { "off" });
    }

    /// Sends the preview's scene live through the current transition.
    pub(super) fn studio_transition(&mut self) {
        self.send_preview_live(self.transition, self.transition_ms);
    }

    /// Sends the preview's scene live through transition `index` over `ms`
    /// (a quick transition passes its own).
    pub(super) fn send_preview_live(&mut self, index: usize, ms: u32) {
        if !self.studio || self.program == self.current {
            return;
        }
        let Some(scene) = self.current_scene() else {
            return;
        };
        self.show_scene_through(&scene.scene, Some((index, ms)));
        self.program = self.current;
        self.publish_scenes();
        self.save_collection();
    }
}
