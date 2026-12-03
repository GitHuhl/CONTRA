//! MORF: a styled tree in, pixels and gestures out.
//!
//! ```
//! use morf::prelude::*;
//! let mut ui = Ui::default();
//! let mut cutoff = 0.5;
//! // One frame: build the tree, hand it in with the input, draw what comes back.
//! let root = col![
//!     body("Filter"),
//!     slider(&mut ui, "cutoff", "Cutoff", &mut cutoff, 0.0..=1.0),
//! ]
//! .gap(S)
//! .pad(M)
//! .fill(Role::Surface);
//! let frame = ui.frame(root, Some(Size::new(240.0, 96.0)), Input::default(), 1.0 / 60.0).unwrap();
//! assert!(frame.scene.paint.len() > 3);
//! // frame.cursor is what to set; frame.tip is the tooltip that came due;
//! // frame.animating says whether to schedule another frame; frame.edits is
//! // every gesture that began or ended, and frame.clipboard is what a copy
//! // wants put on the system clipboard.
//! ```
#![forbid(unsafe_code)]

// The crates underneath, each by name and each its own curated surface: a
// renderer, a layout engine or a pointer model is reached as
// `morf::vello::..`, `morf::layout::..`, never flattened into `morf::`.
pub use morf_geometry as geometry;
pub use morf_input as input;
pub use morf_layout as layout;
pub use morf_layout::motion;
pub use morf_scene as scene;
pub use morf_scene::material;
pub use morf_vello as vello;

mod actions;
pub mod audit;
pub mod host;
pub mod profiling;
mod ui;
pub mod widgets;
pub use actions::SemanticAction;
pub use morf_vello::diagnostics;
pub use widgets::presets;

pub use ui::{
    Clipboard, Edit, Frame, Interaction, MotionPolicy, TextInputState, TextRuns, TipPolicy, Ui,
};

/// What a MORF app writes against, named one by one: the widgets, the DSL,
/// the input a host hands in. No globs, so nothing arrives here because a
/// crate underneath grew it. `Response` is the widgets'; a pointer's
/// per-target report is `morf::input::Response`.
pub mod prelude {
    pub use crate::widgets::presets::{card, chip, glass, panel, tile};
    pub use crate::widgets::{
        BinAxis, BinEdit, Bins, ColorFormat, ColorOpts, Column, Control, CurveEdit, Domain,
        Entered, ExactEntry, Knob, ListEvent, ListItem, ListOptions, ListRow, ListState, MenuRow,
        Modulation, Newline, OklchPicker, Overlay, PickerShape, Pointer, Response, ScrollTo,
        Select, SelectHead, Setting, TOAST_SECS, Tab, Tabs, TextEdit, TextOpts, Variant, bins,
        bins_hover, button, chooser, color_picker, curve, dialog, drag_value, dropdown, group,
        icon_button, knob, menu, meter, oklch_picker, popover, segmented, select, setting, slider,
        stepped, table, tabs, text_edit, text_input, toast, toasts, toggle, tree_row, uniform_list,
        variable_list,
    };
    pub use crate::{Edit, Frame, Interaction, MotionPolicy, SemanticAction, TipPolicy, Ui};
    pub use morf_input::{
        Axis, Button, Buttons, FINE_DRAG, Ime, Input, Key, KeyPress, Mods, PointerInput, Vec2,
    };
    pub use morf_scene::prelude::{
        A11y, Align, Appear, Area, Axes, BorderAlign, BorderRamp, CanvasCache, Cap, Color, Corner,
        CornerStyle, Cursor, Draw, Ease, El, Elevation, Fill, Fit, Font, Gradient, GridTrack, Id,
        Image, IntoEl, Join, Justify, Keys, L, Len, Look, M, Match, Mix, Paints, Path, Pin, Point,
        Radius, Resolver, Role, S, SceneSpec, Shadow, ShapeLayout, Size, Spacing, State, Style,
        Styled, TextAlign, Theme, Turn, Weight, WeldBackend, WeldQuality, Xl, Xs, bar, block, body,
        canvas, canvas_keyed, caption, clamp, col, cq, fits, grid, icon, pct, resolve, row, spacer,
        stack, step, sym, text, title,
    };
    pub use morf_scene::{Capture, Material};
    pub use morf_scene::{Corners, Mode, Palette, Pigment, SpacingToken, Spring};
}

/// The before/after example in `docs/DSL-V2.md`, compiled.
#[cfg(doctest)]
#[doc = include_str!("../../../docs/DSL-V2.md")]
struct DslDoctests;

/// Every runnable `rust` block in the README, compiled and run by
/// `cargo test --doc`; `rust,ignore` blocks remain illustrative by design.
#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
struct ReadmeDoctests;

/// The agent and author guide, `docs/GUIDE.md`, compiled.
#[cfg(doctest)]
#[doc = include_str!("../../../docs/GUIDE.md")]
struct GuideDoctests;

/// The material-welding guide, `docs/MATERIAL-WELDING.md`, compiled.
#[cfg(doctest)]
#[doc = include_str!("../../../docs/MATERIAL-WELDING.md")]
struct WeldingDoctests;

/// Runnable examples for the semantic control compositions.
#[cfg(doctest)]
#[doc = include_str!("../../../docs/SEMANTIC-CONTROLS.md")]
struct SemanticControlDoctests;
