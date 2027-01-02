//! Tooltips and drop-down lists over the preview (docs/concept.md §3.3).
//! Slint draws them inside the window, and so under the native child views
//! libobs draws into. While one is open, the views get a hole where it is.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use i_slint_core::item_tree::ItemRc;
use i_slint_core::properties::ChangeTracker;
use i_slint_core::window::{PopupWindowLocation, WindowAdapter, WindowInner};
use onyxcast_core::ViewHole;

/// How often an open tooltip's place is looked up: it follows the mouse.
const FOLLOW: Duration = Duration::from_millis(33);

thread_local! {
    /// The theme's small corner radius, which tooltips have.
    static RADIUS: Cell<f32> = const { Cell::new(0.0) };
    /// One per window; those of closed windows go with the next new one.
    static WATCHED: RefCell<Vec<Watched>> = const { RefCell::new(Vec::new()) };
}

struct Watched {
    window: Weak<dyn WindowAdapter>,
    _changes: ChangeTracker,
}

/// The corner radius (logical pixels) of tooltips from now on.
pub(crate) fn set_radius(radius: f32) {
    RADIUS.set(radius);
}

/// Keeps `window`'s tooltips and lists in sight over its native views.
pub(crate) fn watch(window: &slint::Window) {
    let adapter = Rc::downgrade(&WindowInner::from_pub(window).window_adapter());
    let follow = slint::Timer::default();
    let changes = ChangeTracker::default();
    changes.init(
        adapter.clone(),
        |window| {
            let window = window.upgrade();
            window.map_or(0, |w| WindowInner::from_pub(w.window()).popups_generation())
        },
        move |window, _| {
            if !cut(window) {
                follow.stop();
            } else if !follow.running() {
                let window = window.clone();
                follow.start(slint::TimerMode::Repeated, FOLLOW, move || {
                    cut(&window);
                });
            }
        },
    );
    WATCHED.with_borrow_mut(|all| {
        all.retain(|w| w.window.strong_count() > 0);
        all.push(Watched {
            window: adapter,
            _changes: changes,
        });
    });
}

/// Cuts the holes for what is open in the window now. Returns whether
/// anything is.
fn cut(window: &Weak<dyn WindowAdapter>) -> bool {
    let Some(adapter) = window.upgrade() else {
        return false;
    };
    let window = adapter.window();
    let scale = window.scale_factor();
    let popups = WindowInner::from_pub(window).active_popups();
    let holes: Vec<ViewHole> = popups
        .iter()
        .filter_map(|popup| {
            let PopupWindowLocation::ChildWindow(at) = &popup.location else {
                return None;
            };
            let size = ItemRc::new_root(popup.component.clone()).geometry().size;
            Some(ViewHole {
                left: (at.x * scale).round() as i32,
                top: (at.y * scale).round() as i32,
                right: ((at.x + size.width) * scale).round() as i32,
                bottom: ((at.y + size.height) * scale).round() as i32,
                radius: (RADIUS.get() * scale).round() as i32,
            })
        })
        .collect();
    drop(popups);
    if let Some(handle) = crate::native_handle(window) {
        onyxcast_core::cut_views(handle, &holes);
    }
    !holes.is_empty()
}
