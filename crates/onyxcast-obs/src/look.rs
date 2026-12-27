//! How a scene item is mixed with what is below it and scaled, and how an
//! interlaced picture becomes a whole one: the choices of OBS' source menu
//! (Blending Mode, Blending Method, Scale Filtering, Deinterlacing).
//!
//! libobs draws all of it; collections save it in OBS' own fields.

use onyxcast_obs_sys as sys;

use crate::{SceneItem, Source};

/// A pair of enums that say the same: what libobs calls it, and we.
macro_rules! choices {
    ($(#[$doc:meta])* $name:ident: $raw:ident { $($(#[$note:meta])* $ours:ident = $theirs:ident),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
        pub enum $name {
            #[default]
            $($(#[$note])* $ours),+
        }

        impl $name {
            /// All of them, in the order menus list them.
            pub const ALL: &[Self] = &[$(Self::$ours),+];

            fn raw(self) -> sys::$raw {
                match self {
                    $(Self::$ours => sys::$theirs),+
                }
            }

            fn from_raw(raw: sys::$raw) -> Self {
                Self::ALL.iter().copied().find(|c| c.raw() == raw).unwrap_or_default()
            }
        }
    };
}

choices! {
    /// How an item is mixed with what is below it.
    Blending: obs_blending_type {
        Normal = OBS_BLEND_NORMAL,
        Additive = OBS_BLEND_ADDITIVE,
        Subtract = OBS_BLEND_SUBTRACT,
        Screen = OBS_BLEND_SCREEN,
        Multiply = OBS_BLEND_MULTIPLY,
        Lighten = OBS_BLEND_LIGHTEN,
        Darken = OBS_BLEND_DARKEN,
    }
}

choices! {
    /// How an item is made larger or smaller.
    Scaling: obs_scale_type {
        /// Whatever draws the source fastest.
        Auto = OBS_SCALE_DISABLE,
        /// Hard pixels, for old games.
        Point = OBS_SCALE_POINT,
        Bilinear = OBS_SCALE_BILINEAR,
        Bicubic = OBS_SCALE_BICUBIC,
        Lanczos = OBS_SCALE_LANCZOS,
        Area = OBS_SCALE_AREA,
    }
}

choices! {
    /// How the two half pictures of old video become a whole one. "2x"
    /// makes a picture of each, for twice the frame rate.
    Deinterlacing: obs_deinterlace_mode {
        Off = OBS_DEINTERLACE_MODE_DISABLE,
        Discard = OBS_DEINTERLACE_MODE_DISCARD,
        Retro = OBS_DEINTERLACE_MODE_RETRO,
        Blend = OBS_DEINTERLACE_MODE_BLEND,
        Blend2x = OBS_DEINTERLACE_MODE_BLEND_2X,
        Linear = OBS_DEINTERLACE_MODE_LINEAR,
        Linear2x = OBS_DEINTERLACE_MODE_LINEAR_2X,
        Yadif = OBS_DEINTERLACE_MODE_YADIF,
        Yadif2x = OBS_DEINTERLACE_MODE_YADIF_2X,
    }
}

/// How an item is drawn, besides its place.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ItemLook {
    pub blending: Blending,
    pub scaling: Scaling,
    /// Mixed as the colours are saved instead of by their light ("SRGB
    /// Off"), as old versions of OBS did.
    pub srgb_off: bool,
}

/// How a source's interlaced video is shown, in every scene.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Interlacing {
    pub mode: Deinterlacing,
    /// Its half pictures begin with the bottom lines.
    pub bottom_first: bool,
}

impl SceneItem {
    pub fn look(&self) -> ItemLook {
        let item = self.raw();
        // SAFETY: the item is live.
        unsafe {
            ItemLook {
                blending: Blending::from_raw(sys::obs_sceneitem_get_blending_mode(item)),
                scaling: Scaling::from_raw(sys::obs_sceneitem_get_scale_filter(item)),
                srgb_off: sys::obs_sceneitem_get_blending_method(item)
                    == sys::OBS_BLEND_METHOD_SRGB_OFF,
            }
        }
    }

    pub fn set_look(&self, look: ItemLook) {
        let item = self.raw();
        let method = if look.srgb_off {
            sys::OBS_BLEND_METHOD_SRGB_OFF
        } else {
            sys::OBS_BLEND_METHOD_DEFAULT
        };
        // SAFETY: the item is live.
        unsafe {
            sys::obs_sceneitem_set_blending_mode(item, look.blending.raw());
            sys::obs_sceneitem_set_blending_method(item, method);
            sys::obs_sceneitem_set_scale_filter(item, look.scaling.raw());
        }
    }
}

impl Source {
    /// How it is deinterlaced; `None` for a source that can't be, because
    /// it isn't a video or a camera.
    pub fn interlacing(&self) -> Option<Interlacing> {
        let source = self.as_ptr();
        // SAFETY: the source is live.
        unsafe {
            let flags = sys::obs_source_get_output_flags(source);
            (flags & sys::OBS_SOURCE_ASYNC != 0).then(|| Interlacing {
                mode: Deinterlacing::from_raw(sys::obs_source_get_deinterlace_mode(source)),
                bottom_first: sys::obs_source_get_deinterlace_field_order(source)
                    == sys::OBS_DEINTERLACE_FIELD_ORDER_BOTTOM,
            })
        }
    }

    /// Does nothing if [`Source::interlacing`] is `None`.
    pub fn set_interlacing(&self, to: Interlacing) {
        if self.interlacing().is_none() {
            return;
        }
        let order = if to.bottom_first {
            sys::OBS_DEINTERLACE_FIELD_ORDER_BOTTOM
        } else {
            sys::OBS_DEINTERLACE_FIELD_ORDER_TOP
        };
        // SAFETY: the source is live; libobs takes the graphics lock itself.
        unsafe {
            sys::obs_source_set_deinterlace_mode(self.as_ptr(), to.mode.raw());
            sys::obs_source_set_deinterlace_field_order(self.as_ptr(), order);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_are_libobs_own() {
        assert_eq!(Blending::ALL.len(), 7);
        assert_eq!(Scaling::ALL.len(), 6);
        assert_eq!(Deinterlacing::ALL.len(), 9);
        for &b in Blending::ALL {
            assert_eq!(Blending::from_raw(b.raw()), b);
        }
        for &s in Scaling::ALL {
            assert_eq!(Scaling::from_raw(s.raw()), s);
        }
        for &d in Deinterlacing::ALL {
            assert_eq!(Deinterlacing::from_raw(d.raw()), d);
        }
        // One a newer OBS saved.
        assert_eq!(Blending::from_raw(99), Blending::Normal);
    }
}
