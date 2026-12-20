//! The Interact window: a browser source shown at its own size in a view of
//! its own, with the mouse and keyboard passed on to it, as in OBS.

use onyxcast_i18n::tr;
use onyxcast_obs::{AsSource, KeyEvent, Modifiers, NativeWindow, Source};

use super::Engine;
use crate::{Event, InteractInfo, InteractMouse, ItemId};

/// Where view pixel `(x, y)` lands on a `source`-sized picture letterboxed
/// into a `view`-sized area (may be outside the source).
fn to_source(view: (u32, u32), source: (u32, u32), (x, y): (i32, i32)) -> (i32, i32) {
    let (vw, vh) = (f64::from(view.0.max(1)), f64::from(view.1.max(1)));
    let (sw, sh) = (f64::from(source.0.max(1)), f64::from(source.1.max(1)));
    let scale = (vw / sw).min(vh / sh);
    let left = ((vw - sw * scale) / 2.0).floor();
    let top = ((vh - sh * scale) / 2.0).floor();
    (
        ((f64::from(x) - left) / scale).round() as i32,
        ((f64::from(y) - top) / scale).round() as i32,
    )
}

/// Passes the mouse at view pixel `at` on to a source shown at its own size
/// in a `view`-sized area.
pub(super) fn send_mouse(
    source: &Source,
    view: (u32, u32),
    action: InteractMouse,
    at: (i32, i32),
    modifiers: Modifiers,
) {
    let (x, y) = to_source(view, source.size(), at);
    match action {
        InteractMouse::Move => source.send_mouse_move(x, y, modifiers, false),
        InteractMouse::Leave => source.send_mouse_move(x, y, modifiers, true),
        InteractMouse::Down { button, clicks } => {
            source.send_mouse_click(x, y, modifiers, button, false, clicks);
        }
        InteractMouse::Up { button } => source.send_mouse_click(x, y, modifiers, button, true, 1),
        InteractMouse::Wheel { dx, dy } => {
            // The page scrolls what is under the pointer, which it knows
            // from moves; the UI may coalesce or skip those (a wheel
            // without a move first, e.g. after a window switch), so the
            // pointer is put there first, as OBS' own events always are.
            source.send_mouse_move(x, y, modifiers, false);
            source.send_mouse_wheel(x, y, modifiers, dx, dy);
        }
    }
}

impl Engine<'_> {
    /// The source the Interact window works with, if it still exists.
    fn interact_source(&self) -> Option<&Source> {
        let id = self.interact_item?;
        (self.scenes.iter())
            .flat_map(|s| &s.items)
            .find(|i| i.id == id)
            .map(|i| &i.source)
    }

    pub(super) fn show_interact(&mut self, item: Option<ItemId>) {
        if let Some(old) = self.interact_source() {
            old.send_focus(false);
        }
        self.interact_item = item;
        if self.interact_source().is_some_and(|s| !s.is_interactive()) {
            self.notice(tr!("Only browser sources can be interacted with"));
            self.interact_item = None;
        }
        self.publish_interact();
    }

    /// Shows the source in the view and tells the UI about it (`None` if it
    /// is gone).
    fn publish_interact(&mut self) {
        let source = self.interact_source();
        if let Some(view) = &self.interact_view {
            view.set_source(source.map(|s| s as &dyn AsSource));
        }
        let info = self
            .interact_item
            .zip(source)
            .map(|(item, source)| InteractInfo {
                item,
                source_name: source.name(),
            });
        if info.is_none() {
            self.interact_item = None;
        }
        self.emit(Event::Interact(info));
    }

    /// After the sources changed: the shown one may be gone or renamed.
    pub(super) fn check_interact(&mut self) {
        if self.interact_item.is_some() {
            self.publish_interact();
        }
    }

    pub(super) fn attach_interact(&mut self, window: NativeWindow, width: u32, height: u32) {
        self.interact_view = None;
        self.interact_size = (width.max(1), height.max(1));
        match self
            .ctx
            .create_display(window, width, height, self.preview_background)
        {
            Ok(view) => {
                view.set_source_own_size(true);
                view.set_source(self.interact_source().map(|s| s as &dyn AsSource));
                self.interact_view = Some(view);
            }
            Err(err) => self.notice(tr!("Interact view unavailable: {0}", err)),
        }
    }

    pub(super) fn interact_mouse(
        &self,
        action: InteractMouse,
        at: (i32, i32),
        modifiers: Modifiers,
    ) {
        if let Some(source) = self.interact_source() {
            send_mouse(source, self.interact_size, action, at, modifiers);
        }
    }

    pub(super) fn interact_key(&self, key: &KeyEvent, up: bool) {
        if let Some(source) = self.interact_source() {
            source.send_key(key, up);
        }
    }

    pub(super) fn interact_focus(&self, focus: bool) {
        if let Some(source) = self.interact_source() {
            source.send_focus(focus);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::to_source;

    #[test]
    fn view_pixels_map_to_source_pixels() {
        // Same size.
        assert_eq!(to_source((800, 600), (800, 600), (10, 20)), (10, 20));
        // Half size, no bars.
        assert_eq!(to_source((400, 300), (800, 600), (100, 150)), (200, 300));
        // Wider view: 100 px bars left and right.
        assert_eq!(to_source((600, 300), (800, 600), (100, 0)), (0, 0));
        assert_eq!(to_source((600, 300), (800, 600), (500, 300)), (800, 600));
    }
}
