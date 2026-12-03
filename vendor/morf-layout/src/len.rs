//! Scalar vocabulary: sizes, insets, spacing tokens, alignment and lengths.
//!
//! The units a tree is written in, with no knowledge of the tree itself. A
//! [`Len`] resolves against a parent extent, a [`Spacing`] against the
//! theme scale handed to `resolve_with`, and both are plain data.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}
impl Size {
    pub const ZERO: Self = Self::new(0.0, 0.0);
    pub const fn new(width: f64, height: f64) -> Self {
        Self { width, height }
    }
    pub(crate) fn main(self, vertical: bool) -> f64 {
        if vertical { self.height } else { self.width }
    }
    pub(crate) fn cross(self, vertical: bool) -> f64 {
        if vertical { self.width } else { self.height }
    }
    pub(crate) fn axes(main: f64, cross: f64, vertical: bool) -> Self {
        if vertical {
            Self::new(cross, main)
        } else {
            Self::new(main, cross)
        }
    }
    pub(crate) fn valid(self, limit: f64) -> bool {
        [self.width, self.height]
            .iter()
            .all(|n| n.is_finite() && *n >= 0.0 && *n <= limit)
    }
}

/// `(width, height)`: `.min_size((40., 30.))`.
/// `(300, 200)`, `(12.5, 8.)`: any pair of numbers.
impl<W: Px, H: Px> From<(W, H)> for Size {
    fn from((width, height): (W, H)) -> Self {
        Self::new(width.px(), height.px())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Insets {
    pub left: f64,
    pub right: f64,
    pub top: f64,
    pub bottom: f64,
}
impl Insets {
    pub const ZERO: Self = Self::all(0.0);
    pub const fn all(v: f64) -> Self {
        Self::symmetric(v, v)
    }
    pub const fn symmetric(horizontal: f64, vertical: f64) -> Self {
        Self {
            left: horizontal,
            right: horizontal,
            top: vertical,
            bottom: vertical,
        }
    }
    pub fn horizontal(self) -> f64 {
        self.left + self.right
    }
    pub fn vertical(self) -> f64 {
        self.top + self.bottom
    }
    pub(crate) fn valid(self, limit: f64) -> bool {
        [self.left, self.right, self.top, self.bottom]
            .iter()
            .all(|v| v.is_finite() && *v >= 0.0 && *v <= limit)
    }
}

/// Cross-axis placement. `Stretch` is the default and means "fill if you are a
/// container, centre if you are content": a column of rows fills its width,
/// a column of labels lines them up down the middle, and neither needs saying.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Align {
    Start,
    Center,
    End,
    #[default]
    Stretch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}
impl Justify {
    pub(crate) fn as_align(self) -> Align {
        match self {
            Self::Start => Align::Start,
            Self::End => Align::End,
            _ => Align::Center,
        }
    }
}

/// A length on one axis. `Auto` is measured, `Px` is fixed, `Pct` is a share
/// of the parent's inner extent -- and counts as `Auto` while the parent is
/// still hugging, since there is nothing to take a share of yet.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Len {
    #[default]
    Auto,
    Px(f64),
    Pct(f64),
    /// CSS `clamp(min, pct%, max)`: a share of the parent that stops at two
    /// pixel bounds. The one length a sidebar wants on a window that is
    /// sometimes 240 px wide and sometimes 2000.
    ///
    /// ```
    /// use morf_layout::{block, resolve, row, Len, Size};
    /// let rail = Len::Clamp { min: 64.0, pct: 30.0, max: 220.0 };
    /// let tree = || row([block(0., 0.).w(rail).id("rail"), block(0., 0.).grow(1.)]);
    /// let at = |w: f64| {
    ///     resolve(&tree(), Some(Size::new(w, 40.)), Default::default())
    ///         .unwrap()
    ///         .frame("rail")
    ///         .unwrap()
    ///         .size
    ///         .width
    /// };
    /// assert_eq!((at(240.), at(200.), at(2000.)), (72., 64., 220.));
    /// ```
    Clamp {
        min: f64,
        pct: f64,
        max: f64,
    },
    /// A share of the nearest ancestor with a definite size on this axis --
    /// CSS `cqw`/`cqh`, without the `container-type` ceremony. `Pct` is a
    /// share of the parent, whatever the parent turned out to be; this is a
    /// share of the box that actually has a size.
    ///
    /// ```
    /// use morf_layout::{block, resolve, row, Len, Size};
    /// // The row hugs, so it is no one's container: the bar takes half of
    /// // the 400 px panel above it, not half of the row around it.
    /// let bar = block(0., 8.).w(Len::Container(50.)).id("bar");
    /// let tree = row([row([bar])]).w(Len::Px(400.));
    /// let l = resolve(&tree, Some(Size::new(400., 8.)), Default::default()).unwrap();
    /// assert_eq!(l.frame("bar").unwrap().size.width, 200.);
    /// ```
    Container(f64),
}
/// A plain number in the DSL: pixels, a weight or a nudge. Every builder
/// argument that is a number takes `impl Px`, so `.at(8, 4)`, `.grow(1)`
/// and `.text_size(12.5)` all compile without a `.0` or a cast.
pub trait Px: Copy {
    fn px(self) -> f64;
}
macro_rules! px {
    ($($t:ty),*) => {$(
        impl Px for $t {
            fn px(self) -> f64 {
                f64::from(self)
            }
        }
    )*};
}
px!(f64, f32, i32, u32);
impl Px for usize {
    #[expect(
        clippy::cast_precision_loss,
        reason = "a pixel count is far below 2^52"
    )]
    fn px(self) -> f64 {
        self as f64
    }
}

/// A bare number is pixels: `.w(120)`, `.w(12.5)`.
impl<T: Px> From<T> for Len {
    fn from(v: T) -> Self {
        Self::Px(v.px())
    }
}
impl Len {
    pub(crate) fn px(self) -> Option<f64> {
        match self {
            Self::Px(v) => Some(v),
            _ => None,
        }
    }
    /// `container` is the nearest definite ancestor extent on this axis;
    /// without one, a container share degrades to a share of the parent.
    pub(crate) fn fixed(self, parent: f64, container: Option<f64>) -> Option<f64> {
        match self {
            Self::Auto => None,
            Self::Px(v) => Some(v),
            Self::Pct(p) => Some(parent * p / 100.0),
            Self::Clamp { min, pct, max } => Some((parent * pct / 100.0).clamp(min, max)),
            Self::Container(p) => Some(container.unwrap_or(parent) * p / 100.0),
        }
    }
    pub(crate) fn valid(self, limit: f64) -> bool {
        match self {
            Self::Auto => true,
            Self::Px(v) => v.is_finite() && (0.0..=limit).contains(&v),
            Self::Pct(p) | Self::Container(p) => p.is_finite() && (0.0..=100.0).contains(&p),
            Self::Clamp { min, pct, max } => {
                Self::Pct(pct).valid(limit)
                    && Self::Px(min).valid(limit)
                    && Self::Px(max).valid(limit)
                    && min <= max
            }
        }
    }
}
