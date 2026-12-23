//! Projectors (`docs/concept.md` §5.16): the program, studio mode's
//! preview, a scene, a source or the multiview in a window of its own. Each
//! has a display of its own, letterboxed on black like OBS's. Scenes and
//! sources go by name; a projector whose scene or source is gone is closed.
//! The Multiview panel's view is one of them too, [`MULTIVIEW_PANEL`].

use onyxcast_i18n::tr;
use onyxcast_obs::{AsSource, Display, NativeWindow};

use super::{Engine, multiview};
use crate::{Event, MULTIVIEW_PANEL, ProjectorTarget};

/// Around the picture, as in OBS's projectors.
const BACKGROUND: [u8; 3] = [0, 0, 0];

pub(super) struct Projector {
    id: u64,
    target: ProjectorTarget,
    view: View,
    /// The source the view shows (null: the main view), to notice changes.
    shown: usize,
}

enum View {
    One(Display),
    Multi(Box<multiview::View>),
}

/// What a target shows now: `Some(None)` for the main view, `None` if its
/// scene or source is gone.
type Shown<'a> = Option<Option<&'a dyn AsSource>>;

impl Engine<'_> {
    /// What `target` shows now.
    fn projector_source(&self, target: &ProjectorTarget) -> Shown<'_> {
        match target {
            // The multiview looks after its scenes itself.
            ProjectorTarget::Program | ProjectorTarget::Multiview => Some(None),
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
        if target == ProjectorTarget::Multiview {
            return self.attach_multiview(id, window, width, height);
        }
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
            view: View::One(view),
            shown,
        });
    }

    /// The next sync fills it.
    fn attach_multiview(&mut self, id: u64, window: NativeWindow, width: u32, height: u32) {
        // The panel is a part of the main window, a projector isn't.
        let background = if id == MULTIVIEW_PANEL {
            self.preview_background
        } else {
            BACKGROUND
        };
        match self.new_multiview(window, width, height, background) {
            Ok(view) => self.projectors.push(Projector {
                id,
                target: ProjectorTarget::Multiview,
                view: View::Multi(Box::new(view)),
                shown: 0,
            }),
            Err(err) => {
                self.notice(tr!("Multiview unavailable: {0}", err));
                self.emit(Event::ProjectorClosed(id));
            }
        }
    }

    /// The multiview with this id.
    pub(super) fn multiview_view(&self, id: u64) -> Option<&multiview::View> {
        self.projectors.iter().find_map(|p| match &p.view {
            View::Multi(view) if p.id == id => Some(&**view),
            _ => None,
        })
    }

    pub(super) fn resize_projector(&mut self, id: u64, width: u32, height: u32) {
        match self.projector_view(id) {
            Some(View::One(view)) => view.resize(width, height),
            Some(View::Multi(view)) => view.resize(width, height),
            None => {}
        }
    }

    pub(super) fn set_projector_enabled(&mut self, id: u64, enabled: bool) {
        match self.projector_view(id) {
            Some(View::One(view)) => view.set_enabled(enabled),
            Some(View::Multi(view)) => view.set_enabled(enabled),
            None => {}
        }
    }

    fn projector_view(&mut self, id: u64) -> Option<&mut View> {
        (self.projectors.iter_mut())
            .find(|p| p.id == id)
            .map(|p| &mut p.view)
    }

    /// The Multiview panel follows the theme's preview background.
    pub(super) fn set_multiview_background(&mut self, rgb: [u8; 3]) {
        if let Some(View::Multi(view)) = self.projector_view(MULTIVIEW_PANEL) {
            view.set_background(rgb);
        }
    }

    /// Lets go of every scene and source, so a collection can be closed;
    /// the next sync shows the new one's.
    pub(super) fn empty_projectors(&mut self) {
        for p in &mut self.projectors {
            match &mut p.view {
                View::One(view) => view.set_source(None),
                View::Multi(view) => view.clear(),
            }
            p.shown = 0;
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
        // Taken out meanwhile, as they are changed by what the engine has.
        let mut projectors = std::mem::take(&mut self.projectors);
        for p in &mut projectors {
            if let View::Multi(view) = &mut p.view {
                self.sync_multiview(view);
            }
        }
        self.projectors = projectors;
        let mut gone = Vec::new();
        let mut changed = Vec::new();
        for (index, p) in self.projectors.iter().enumerate() {
            match self.projector_source(&p.target) {
                None => gone.push(index),
                Some(source) => {
                    let ptr = source.map_or(0, |s| s.source_ptr() as usize);
                    if ptr != p.shown
                        && let View::One(view) = &p.view
                    {
                        view.set_source(source);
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
