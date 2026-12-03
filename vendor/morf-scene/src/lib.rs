//! A styled element tree lowered to a resolved, paint-ordered scene.
//!
//! The [`El`] DSL and its `row!`/`col!`/`stack!`/`grid!` sugar build the tree,
//! [`Styled`] and [`Paints`] decorate it, and [`resolve`] walks it once
//! against a [`Theme`] into a z-ordered [`ResolvedScene`] paint list.
//!
//! Renderer-independent, `forbid(unsafe_code)`. Layout frames and painted
//! geometry stay separate: a node's outline may be its own rounded frame or
//! the filleted union of its children, and every shell is a true parallel
//! inset of the outline before it.
//!
//! What this crate is not: it holds no widgets and no state (`morf::widgets`),
//! no event loop or input handling (`morf`), and no rasterizer (`morf-vello`).
//!
//! The compact spelling, which says the same thing:
//!
//! ```
//! use morf_scene::prelude::*;
//! # let _before =
//! col([row([text("Filter"), spacer(), text("on")])
//!     .align(Align::Center)
//!     .justify(Justify::SpaceBetween)
//!     .w(Len::Px(240.))])
//! # ; let _after =
//! col![row!["Filter", spacer(), "on"].between().w(240)]
//! # ;
//! ```
#![forbid(unsafe_code)]

mod regions;
mod surfaces;
pub use morf_geometry::BorderAlign;
pub use regions::ShapeLayout;
mod border_ramp;
pub use border_ramp::BorderRamp;
mod declaration;
mod dsl;
#[doc(hidden)]
pub use declaration::clear_declaration_storage;
mod editable;
mod element;
pub use editable::{EditableText, TextGeometry, TextLineGeometry};
mod external;
mod material_weld;
mod scene;
pub use external::{ExternalWeld, WeldBackend};
pub mod material;
pub use material::{Capture, CaptureError, CaptureLayer, Material, resize_capture};

pub use morf_weld::{Channel as WeldChannel, Quality as WeldQuality, Weld, WeldCache};

pub use dsl::{body, caption, title};
pub use element::{
    A11y, Appear, Canvas, CanvasCache, Carve, Content, Draw, El, Element, Extras, IntoEl, Memo,
    Outline, Paints, Semantics, State, StateStyle, Styled, TextAlign, TextRole, bar, block, canvas,
    canvas_keyed, col, fits, grid, icon, row, spacer, stack, text,
};
pub use morf_geometry::CornerStyle;
/// A [`Draw::stroke`]'s ends and corners, kurbo's own.
pub use morf_geometry::kurbo::{Cap, Join};
pub use morf_layout::motion::{Ease, Keys, Spring, curve};
pub use morf_layout::{
    Align, Area, Frame, GridTrack, Id, Insets, Justify, Layout, Len, Limits, Match, Node, Pad, Pin,
    Px, Size, Spacing, SpacingScale, SpacingToken, Turn,
};
pub use morf_style::{
    Color, Corner, Corners, Cursor, Elevation, Fill, Fit, Gradient, GradientKind, Image, Look, Mix,
    Mode, Paint, Palette, Pigment, Radius, RasterSource, Role, Shadow, ShadowKind, Stroke, Style,
    Theme, TypeScale, Vector, VectorCommand,
};
pub use morf_text::{Axes, Font, Weight};
pub use scene::bar;
pub use scene::{
    FallbackSource, Layer, LocalPose, Painted, PlacedPath, ResolvedScene, ResolvedSurface,
    Resolver, SceneError, SceneSpec, Text, TextGlyph, push_index, resolve,
};

/// Everything a scene file needs, including the spacing tokens as bare
/// names: `.gap(M).pad(L)`.
pub mod prelude {
    pub use crate::material::{Capture, Material};
    pub use crate::{
        A11y, Align, Appear, Area, Axes, BorderAlign, BorderRamp, CanvasCache, Cap, Color, Corner,
        Cursor, Draw, Ease, El, Elevation, Fill, Fit, Font, Gradient, GridTrack, Id, Image, IntoEl,
        Join, Justify, Keys, Len, Look, Match, Mix, Paints, Pin, Radius, Resolver, Role, SceneSpec,
        Shadow, ShapeLayout, Size, State, Style, Styled, TextAlign, Theme, Turn, Weight,
        WeldBackend, WeldQuality, bar, block, body, canvas, canvas_keyed, caption, col, fits, grid,
        icon, resolve, row, spacer, stack, text, title,
    };
    pub use morf_geometry::{CornerStyle, Path, Point};
    pub use morf_layout::Spacing;
    pub use morf_layout::SpacingToken::{L, M, S, Xl, Xs};
    /// The icon codepoints: `icon(sym::HOME)`.
    pub use morf_symbols::sym;
    /// `n` steps of the theme's spacing unit: `.gap(step(1.5))`, for the
    /// values between `Xs` and `Xl`.
    ///
    /// ```
    /// use morf_scene::prelude::*;
    /// let row = row!["a", "b"].gap(step(2.));
    /// assert_eq!(step(2.).resolve(Default::default()), 8.);
    /// ```
    pub fn step(n: impl crate::Px) -> Spacing {
        Spacing::step(n.px())
    }
    /// A percentage length: `.w(pct(50))`.
    pub fn pct(p: impl crate::Px) -> Len {
        Len::Pct(p.px())
    }
    /// A share of the nearest ancestor with a definite size on that axis --
    /// CSS `cqw`/`cqh`, without having to declare the container. The badge
    /// is a fifth of the panel, whatever the hugging row between them does:
    ///
    /// ```
    /// use morf_scene::prelude::*;
    /// let badge = block(0., 12.).w(cq(20.)).id("badge");
    /// let panel = col![row![badge]].w(400.);
    /// let scene = resolve(&SceneSpec::new(panel)).unwrap();
    /// assert_eq!(scene.surface("badge").unwrap().frame.size.width, 80.);
    /// ```
    pub fn cq(p: impl crate::Px) -> Len {
        Len::Container(p.px())
    }
    /// A fluid length with two stops -- CSS `clamp(min, pct%, max)`. The rail
    /// tracks the window between 64 and 220 px and neither collapses at 240
    /// nor sprawls at 2000. The percentage is of the parent; for a share of
    /// the nearest sized ancestor instead, see [`cq`]:
    ///
    /// ```
    /// use morf_scene::prelude::*;
    /// let rail = col![text("Filters")].w(clamp(64., 30., 220.)).id("rail");
    /// let row = row![rail, block(0., 0.).grow(1.)];
    /// let scene =
    ///     resolve(&SceneSpec::new(row).offered(Size::new(240., 80.))).unwrap();
    /// assert_eq!(scene.surface("rail").unwrap().frame.size.width, 72.);
    /// ```
    pub fn clamp(min: impl crate::Px, pct: impl crate::Px, max: impl crate::Px) -> Len {
        Len::Clamp {
            min: min.px(),
            pct: pct.px(),
            max: max.px(),
        }
    }
}

// Keep the named live-text contract runnable with targeted --lib validation.
#[cfg(test)]
extern crate self as morf_scene;
#[cfg(test)]
#[path = "../tests/text_cache_hardening.rs"]
mod text_cache_contract;
