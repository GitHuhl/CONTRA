//! Material and surface verbs for MORF's element tree, plus paint-only capture
//! of a resolved scene ([`Capture`], [`resize_capture`]).

mod capture;
mod verbs;

pub use capture::{Capture, CaptureError, CaptureLayer, resize_capture};
pub use verbs::Material;

pub mod prelude {
    pub use super::{Capture, Material};
    pub use crate::prelude::*;
}
