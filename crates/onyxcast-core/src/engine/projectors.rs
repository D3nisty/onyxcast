//! Projectors (`docs/concept.md` §5.16): the program, studio mode's
//! preview, a scene or a source in a window of its own. Each has a display
//! of its own, letterboxed on black like OBS's. Scenes and sources go by
//! name; a projector whose scene or source is gone is closed.

use onyxcast_i18n::tr;
use onyxcast_obs::{AsSource, Display, NativeWindow};

use super::Engine;
use crate::{Event, ProjectorTarget};

/// Around the picture, as in OBS's projectors.
const BACKGROUND: [u8; 3] = [0, 0, 0];

pub(super) struct Projector {
    id: u64,
    target: ProjectorTarget,
    view: Display,
    /// The source the view shows (null: the main view), to notice changes.
    shown: usize,
}

/// What a target shows now: `Some(None)` for the main view, `None` if its
/// scene or source is gone.
type Shown<'a> = Option<Option<&'a dyn AsSource>>;

impl Engine<'_> {
    /// What `target` shows now.
    fn projector_source(&self, target: &ProjectorTarget) -> Shown<'_> {
        match target {
            ProjectorTarget::Program => Some(None),
            // Outside studio mode the preview is the program.
            ProjectorTarget::Preview => Some(
                (self.studio)
                    .then(|| self.current_scene())
                    .flatten()
                    .map(|s| &s.scene as &dyn AsSource),
            ),
            ProjectorTarget::Scene(name) => (self.scenes.iter())
                .find(|s| s.name == *name)
                .map(|s| Some(&s.scene as &dyn AsSource)),
            ProjectorTarget::Source(name) => (self.scenes.iter().flat_map(|s| &s.items))
                .find(|i| i.name == *name)
                .map(|i| Some(&i.source as &dyn AsSource)),
        }
    }

    pub(super) fn attach_projector(
        &mut self,
        id: u64,
        target: ProjectorTarget,
        window: NativeWindow,
        width: u32,
        height: u32,
    ) {
        self.projectors.retain(|p| p.id != id);
        let Some(source) = self.projector_source(&target) else {
            self.notice(tr!(
                "Projector not opened: \"{0}\" doesn't exist",
                target.name().unwrap_or_default()
            ));
            self.emit(Event::ProjectorClosed(id));
            return;
        };
        let view = match (self.ctx).create_display(window, width, height, BACKGROUND) {
            Ok(view) => view,
            Err(err) => {
                self.notice(tr!("Projector unavailable: {0}", err));
                self.emit(Event::ProjectorClosed(id));
                return;
            }
        };
        view.set_source_own_size(matches!(target, ProjectorTarget::Source(_)));
        view.set_source(source);
        let shown = source.map_or(0, |s| s.source_ptr() as usize);
        self.projectors.push(Projector {
            id,
            target,
            view,
            shown,
        });
    }

    pub(super) fn resize_projector(&self, id: u64, width: u32, height: u32) {
        if let Some(p) = self.projectors.iter().find(|p| p.id == id) {
            p.view.resize(width, height);
        }
    }

    pub(super) fn set_projector_enabled(&self, id: u64, enabled: bool) {
        if let Some(p) = self.projectors.iter().find(|p| p.id == id) {
            p.view.set_enabled(enabled);
        }
    }

    pub(super) fn close_projector(&mut self, id: u64) {
        self.projectors.retain(|p| p.id != id);
        self.emit(Event::ProjectorClosed(id));
    }

    /// Projectors of a scene or source called `old` show it as `new`.
    pub(super) fn projectors_renamed(&mut self, old: &str, new: &str) {
        for p in &mut self.projectors {
            let renamed = match &p.target {
                ProjectorTarget::Scene(name) if name == old => ProjectorTarget::Scene(new.into()),
                ProjectorTarget::Source(name) if name == old => ProjectorTarget::Source(new.into()),
                _ => continue,
            };
            p.target = renamed.clone();
            (self.events)(Event::ProjectorRenamed {
                id: p.id,
                target: renamed,
            });
        }
    }

    /// After every command: projectors follow what their target shows now
    /// (the preview follows the scene being edited), and close when their
    /// scene or source is gone.
    pub(super) fn sync_projectors(&mut self) {
        if self.projectors.is_empty() {
            return;
        }
        let mut gone = Vec::new();
        let mut changed = Vec::new();
        for (index, p) in self.projectors.iter().enumerate() {
            match self.projector_source(&p.target) {
                None => gone.push(index),
                Some(source) => {
                    let ptr = source.map_or(0, |s| s.source_ptr() as usize);
                    if ptr != p.shown {
                        p.view.set_source(source);
                        changed.push((index, ptr));
                    }
                }
            }
        }
        for (index, ptr) in changed {
            self.projectors[index].shown = ptr;
        }
        for index in gone.into_iter().rev() {
            let Projector { id, target, .. } = self.projectors.remove(index);
            // The display is gone now; the UI closes the window on the event.
            self.notice(gone_notice(&target));
            self.emit(Event::ProjectorClosed(id));
        }
    }
}

/// What the user is told when a projector's scene or source is gone.
fn gone_notice(target: &ProjectorTarget) -> String {
    let name = target.name().unwrap_or_default();
    match target {
        ProjectorTarget::Source(_) => {
            tr!("Projector closed: the source \"{0}\" is gone", name)
        }
        _ => tr!("Projector closed: the scene \"{0}\" is gone", name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_names_what_went() {
        assert_eq!(
            gone_notice(&ProjectorTarget::Scene("BRB".into())),
            "Projector closed: the scene \"BRB\" is gone"
        );
        assert_eq!(
            gone_notice(&ProjectorTarget::Source("Cam".into())),
            "Projector closed: the source \"Cam\" is gone"
        );
    }
}
