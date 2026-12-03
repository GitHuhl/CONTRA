//! The tree: [`Node`], its builders and the payload it carries.
//!
//! Everything here is declaration. No measuring, no arranging -- a `Node`
//! is what the caller wrote down, and the solver reads it without
//! changing it.

use super::*;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Kind<P> {
    /// Opaque content of a declared size.
    Leaf,
    /// Content the solver cannot size itself -- text, mostly. Measured by the
    /// callback handed to [`resolve_with`]. Children pushed onto it sit over
    /// it, as on a stack: a carve, a badge.
    Content(Vec<Node<P>>),
    Branch {
        vertical: bool,
        children: Vec<Node<P>>,
    },
    Overlay(Vec<Node<P>>),
    Grid {
        cols: usize,
        children: Vec<Node<P>>,
    },
    /// Candidates in order of preference. See [`Node::fits`].
    Fits(Vec<Node<P>>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node<P = ()> {
    pub(crate) id: Option<Id>,
    pub(crate) kind: Kind<P>,
    pub(crate) payload: P,
    pub(crate) gap: Spacing,
    /// Pixel insets, unless `pad` names a token for all four sides.
    pub(crate) padding: Insets,
    pub(crate) pad: Option<Spacing>,
    pub(crate) minimum: Size,
    pub(crate) width: Len,
    pub(crate) height: Len,
    pub(crate) grow: f64,
    pub(crate) basis: Option<f64>,
    pub(crate) shrink: f64,
    pub(crate) align: Align,
    pub(crate) align_self: Option<Align>,
    pub(crate) justify: Justify,
    pub(crate) anchor: Option<(Align, Align)>,
    /// Where this node asks to sit, per physical axis (x, y): see
    /// [`Node::left`]. Overrides `anchor` in a cell and `align_self` across
    /// a row or column; along one it is an auto margin.
    pub(crate) place: [Option<Align>; 2],
    pub(crate) offset: [f64; 2],
    /// Children may overflow the main axis; the frame clips them and
    /// `scrolled` slides them. Implies `clip`.
    pub(crate) scroll: bool,
    pub(crate) clip: bool,
    pub(crate) scrolled: [f64; 2],
    /// Pinned to the enclosing scroll viewport's leading edge; see
    /// [`Node::sticky`]. Stays in flow, unlike a float.
    pub(crate) sticky: bool,
    /// Out of flow: takes no space in its parent and sits like a stack
    /// child, anchored and offset within the parent's padding box. Tooltips,
    /// popups, drag ghosts.
    pub(crate) float: bool,
    /// Break the flow into lines when the children no longer fit the main
    /// axis. Branches only.
    pub(crate) wrap: bool,
    /// Grid cells only: how many columns this cell occupies.
    pub(crate) span: usize,
    /// Placement order among siblings; ties keep declaration order. Frames
    /// stay in declaration order regardless.
    pub(crate) order: i32,
    /// What most nodes never set, boxed on first write so a builder call
    /// moves a small node. Read it through [`Node::rare`].
    pub(crate) rare: Option<Box<Rare>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Rare {
    /// The gap between wrapped lines and grid rows; `None` is `gap`. See
    /// [`Node::line_gap`].
    pub(crate) line_gap: Option<Spacing>,
    pub(crate) grid_tracks: Option<Vec<crate::GridTrack>>,
    pub(crate) grid_rows: Option<Vec<crate::GridTrack>>,
    pub(crate) grid_position: Option<[usize; 2]>,
    pub(crate) grid_row_span: usize,
    pub(crate) maximum: Option<Size>,
    pub(crate) layout_extent_limit: Option<f64>,
    pub(crate) aspect: Option<f64>,
    /// Contain the aspect in both offered axes rather than deriving height.
    pub(crate) aspect_fit: bool,
    /// Anchored placement for a float; see [`Node::pin`].
    pub(crate) pin: Option<Pin>,
    /// Grids only: the narrowest a column may get before the grid drops one.
    pub(crate) min_col: Option<f64>,
    /// An out-of-flow child painted below siblings inside the parent clip.
    pub(crate) underlay: bool,
    /// Local out-of-flow decoration painted above foreground siblings.
    pub(crate) overlay: bool,
    /// The top and bottom padding when `.pad((x, y))` named a token on
    /// either axis; `Node::pad` then holds the left and right.
    pub(crate) pad_y: Option<Spacing>,
    /// Percent of the parent's box the anchor point sits at; see
    /// [`Node::at_pct`].
    pub(crate) at_pct: Option<[f64; 2]>,
    /// A quarter turn; see [`Node::turn`].
    pub(crate) turn: Option<Turn>,
}

/// A quarter turn for [`Node::turn`]: clockwise, or counter-clockwise (a
/// vertical rail word read bottom to top).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    Cw,
    Ccw,
}
impl Turn {
    /// The rotation in radians, clockwise positive (screen y points down).
    pub fn radians(self) -> f64 {
        match self {
            Self::Cw => std::f64::consts::FRAC_PI_2,
            Self::Ccw => -std::f64::consts::FRAC_PI_2,
        }
    }
}
impl Rare {
    const NONE: Self = Self {
        line_gap: None,
        grid_tracks: None,
        grid_rows: None,
        grid_position: None,
        grid_row_span: 1,
        maximum: None,
        layout_extent_limit: None,
        aspect: None,
        aspect_fit: false,
        pin: None,
        min_col: None,
        underlay: false,
        overlay: false,
        pad_y: None,
        at_pct: None,
        turn: None,
    };
    pub(crate) fn fitted_aspect(&self, offered: Size) -> Option<Size> {
        let ratio = self.aspect.filter(|_| self.aspect_fit)?;
        let limit = self.maximum.unwrap_or(offered);
        let width = offered
            .width
            .min(limit.width)
            .min(offered.height.min(limit.height) * ratio);
        Some(Size::new(width, width / ratio))
    }
}

impl<P: Default> Node<P> {
    pub(crate) fn new(kind: Kind<P>) -> Self {
        Self {
            id: None,
            kind,
            payload: P::default(),
            gap: Spacing::Px(0.0),
            padding: Insets::ZERO,
            pad: None,
            minimum: Size::ZERO,
            width: Len::Auto,
            height: Len::Auto,
            grow: 0.0,
            basis: None,
            shrink: 1.0,
            align: Align::Stretch,
            align_self: None,
            justify: Justify::Start,
            anchor: None,
            place: [None; 2],
            offset: [0.0; 2],
            scroll: false,
            clip: false,
            scrolled: [0.0; 2],
            sticky: false,
            float: false,
            wrap: false,
            span: 1,
            order: 0,
            rare: None,
        }
    }
    /// Content whose size is already known: an icon cell, a spacer.
    pub fn block(width: impl Into<Len>, height: impl Into<Len>) -> Self {
        Self::new(Kind::Leaf).size(width, height)
    }
    /// Content measured by the callback given to [`resolve_with`].
    pub fn content() -> Self {
        Self::new(Kind::Content(Vec::new()))
    }
    /// Children laid out left to right.
    pub fn row(children: impl IntoIterator<Item = Self>) -> Self {
        Self::new(Kind::Branch {
            vertical: false,
            children: children.into_iter().collect(),
        })
    }
    /// Children laid out top to bottom.
    pub fn col(children: impl IntoIterator<Item = Self>) -> Self {
        Self::new(Kind::Branch {
            vertical: true,
            children: children.into_iter().collect(),
        })
    }
    /// Children sharing one rect, back to front. Each may `anchor` itself.
    pub fn stack(children: impl IntoIterator<Item = Self>) -> Self {
        Self::new(Kind::Overlay(children.into_iter().collect()))
    }
    /// Children flowed into `cols` equal columns, row by row. Rows take the
    /// height of their tallest child and share any surplus equally.
    pub fn grid(cols: usize, children: impl IntoIterator<Item = Self>) -> Self {
        Self::new(Kind::Grid {
            cols,
            children: children.into_iter().collect(),
        })
    }
    /// Candidates in order of preference, largest first: the first one whose
    /// measured size fits the space this node is offered is the one laid out,
    /// and the rest are given empty frames. SwiftUI's `ViewThatFits`.
    ///
    /// The candidates are already built, so nothing is measured twice and
    /// there is no second build pass -- which is the whole reason to prefer
    /// it to a width branch in the caller. An axis this node has no definite
    /// size on never rejects a candidate; the last one is the fallback.
    ///
    /// ```
    /// use morf_layout::{block, resolve, Node, Size};
    /// let bar = Node::fits([
    ///     block(300., 20.).id("wide"),
    ///     block(120., 20.).id("mid"),
    ///     block(40., 20.).id("thin"),
    /// ]);
    /// let shown = |w: f64| {
    ///     let l = resolve(&bar, Some(Size::new(w, 20.)), Default::default()).unwrap();
    ///     ["wide", "mid", "thin"]
    ///         .iter()
    ///         .find(|k| l.frame(k).unwrap().size.width > 0.)
    ///         .copied()
    ///         .unwrap()
    /// };
    /// assert_eq!((shown(400.), shown(200.), shown(60.)), ("wide", "mid", "thin"));
    /// ```
    pub fn fits(candidates: impl IntoIterator<Item = Self>) -> Self {
        Self::new(Kind::Fits(candidates.into_iter().collect()))
    }
}
/// A toolbar: `start` packed left, `end` packed right and `middle` centred
/// on the bar itself, however wide either side is. `row(..).between()`
/// centres the middle only between its neighbours, so a wide left side
/// drags it off-centre; here the two sides take equal shares instead.
///
/// ```
/// use morf_layout::{bar, block, resolve, Size};
/// let b = bar(block(60, 10), block(20, 10).id("mid"), block(10, 10));
/// let l = resolve(&b, Some(Size::new(200., 10.)), Default::default()).unwrap();
/// assert_eq!(l.frame("mid").unwrap().x, 90.);
/// ```
pub fn bar<P: Default>(start: Node<P>, middle: Node<P>, end: Node<P>) -> Node<P> {
    Node::row([
        Node::row([start]).flex(1),
        middle,
        Node::row([end]).flex(1).justify(Justify::End),
    ])
    .align(Align::Center)
}

impl<P> Node<P> {
    pub(crate) fn rare(&self) -> &Rare {
        static NONE: Rare = Rare::NONE;
        self.rare.as_deref().unwrap_or(&NONE)
    }
    fn rare_mut(&mut self) -> &mut Rare {
        self.rare.get_or_insert_with(|| Box::new(Rare::NONE))
    }
    /// Name this node, so `Layout::frame` can find it. Structural nodes need no
    /// name and cost nothing unnamed.
    /// ```
    /// use morf_layout::{block, Id};
    /// assert_eq!(block(1., 1.).id(Id::of("osc").slot(3)).key(), Some("osc/3"));
    /// ```
    pub fn id(mut self, id: impl Into<Id>) -> Self {
        self.id = Some(id.into());
        self
    }
    /// Set this node's local layout extent ceiling. It can narrow the solve's
    /// global ceiling, never raise it. Descendants keep their own ceilings;
    /// runtime virtual collections set these individually for viewport and
    /// content. Invalid ceilings are rejected when validating or resolving.
    pub fn set_layout_extent_limit(&mut self, extent: f64) {
        self.rare_mut().layout_extent_limit = Some(extent);
    }

    /// This node's local ceiling, before the solve's global ceiling is applied.
    pub fn layout_extent_limit(&self) -> Option<f64> {
        self.rare().layout_extent_limit
    }

    /// Validate this node's authored layout values against its local/global
    /// ceiling. This is shallow: it does not walk children, check duplicate
    /// IDs, measure intrinsic content, or resolve spacing tokens.
    pub fn validate_layout_values(&self, limits: crate::Limits) -> Result<(), crate::Error> {
        if !limits.extent.is_finite()
            || limits.extent <= 0.0
            || limits.nodes == 0
            || limits.depth > 256
        {
            return Err(crate::Error::InvalidValue);
        }
        crate::measure::validate_node(self, limits)
    }

    pub fn key(&self) -> Option<&str> {
        self.id.as_deref()
    }
    /// The node's [`Id`], when it has one; [`Node::key`] as a `&str`.
    pub fn ident(&self) -> Option<&Id> {
        self.id.as_ref()
    }
    pub fn with(mut self, payload: P) -> Self {
        self.payload = payload;
        self
    }
    pub fn payload(&self) -> &P {
        &self.payload
    }
    pub fn payload_mut(&mut self) -> &mut P {
        &mut self.payload
    }
    pub fn children(&self) -> &[Self] {
        match &self.kind {
            Kind::Branch { children, .. }
            | Kind::Overlay(children)
            | Kind::Content(children)
            | Kind::Grid { children, .. }
            | Kind::Fits(children) => children,
            Kind::Leaf => &[],
        }
    }
    pub fn children_mut(&mut self) -> &mut [Self] {
        match &mut self.kind {
            Kind::Branch { children, .. }
            | Kind::Overlay(children)
            | Kind::Content(children)
            | Kind::Grid { children, .. }
            | Kind::Fits(children) => children,
            Kind::Leaf => &mut [],
        }
    }
    /// This node with no children: the same kind and declaration, emptied.
    /// Two shells compare equal when everything but the children does.
    pub fn shell(&self) -> Self
    where
        P: Clone,
    {
        let kind = match &self.kind {
            Kind::Leaf => Kind::Leaf,
            Kind::Content(_) => Kind::Content(Vec::new()),
            Kind::Branch { vertical, .. } => Kind::Branch {
                vertical: *vertical,
                children: Vec::new(),
            },
            Kind::Overlay(_) => Kind::Overlay(Vec::new()),
            Kind::Grid { cols, .. } => Kind::Grid {
                cols: *cols,
                children: Vec::new(),
            },
            Kind::Fits(_) => Kind::Fits(Vec::new()),
        };
        Self {
            id: self.id.clone(),
            kind,
            payload: self.payload.clone(),
            gap: self.gap,
            padding: self.padding,
            pad: self.pad,
            minimum: self.minimum,
            width: self.width,
            height: self.height,
            grow: self.grow,
            basis: self.basis,
            shrink: self.shrink,
            align: self.align,
            align_self: self.align_self,
            justify: self.justify,
            anchor: self.anchor,
            place: self.place,
            offset: self.offset,
            scroll: self.scroll,
            clip: self.clip,
            scrolled: self.scrolled,
            sticky: self.sticky,
            float: self.float,
            wrap: self.wrap,
            span: self.span,
            order: self.order,
            rare: self.rare.clone(),
        }
    }
    /// Whether `o` is declared as this node is, children aside, with
    /// `payload` judging the payloads. A [`shell`](Self::shell) compares
    /// equal to the node it was taken from.
    pub fn same_shell(&self, o: &Self, payload: impl FnOnce(&P, &P) -> bool) -> bool {
        let Self {
            id,
            kind,
            payload: mine,
            gap,
            padding,
            pad,
            minimum,
            width,
            height,
            grow,
            basis,
            shrink,
            align,
            align_self,
            justify,
            anchor,
            place,
            offset,
            scroll,
            clip,
            scrolled,
            sticky,
            float,
            wrap,
            span,
            order,
            rare,
        } = self;
        let kind = std::mem::discriminant(kind) == std::mem::discriminant(&o.kind)
            && match (kind, &o.kind) {
                (Kind::Branch { vertical: v, .. }, Kind::Branch { vertical: w, .. }) => v == w,
                (Kind::Grid { cols: c, .. }, Kind::Grid { cols: d, .. }) => c == d,
                _ => true,
            };
        kind && *id == o.id
            && *gap == o.gap
            && *padding == o.padding
            && *pad == o.pad
            && *minimum == o.minimum
            && *width == o.width
            && *height == o.height
            && *grow == o.grow
            && *basis == o.basis
            && *shrink == o.shrink
            && *align == o.align
            && *align_self == o.align_self
            && *justify == o.justify
            && *anchor == o.anchor
            && *place == o.place
            && *offset == o.offset
            && *scroll == o.scroll
            && *clip == o.clip
            && *scrolled == o.scrolled
            && *sticky == o.sticky
            && *float == o.float
            && *wrap == o.wrap
            && *span == o.span
            && *order == o.order
            && *rare == o.rare
            && payload(mine, &o.payload)
    }
    /// Move `from`'s children under this node, returning the ones this node
    /// held. A leaf takes none and hands `from`'s back.
    pub fn swap_children(&mut self, from: &mut Self) {
        let mine = match &mut self.kind {
            Kind::Branch { children, .. }
            | Kind::Overlay(children)
            | Kind::Content(children)
            | Kind::Grid { children, .. }
            | Kind::Fits(children) => children,
            Kind::Leaf => return,
        };
        match &mut from.kind {
            Kind::Branch { children, .. }
            | Kind::Overlay(children)
            | Kind::Content(children)
            | Kind::Grid { children, .. }
            | Kind::Fits(children) => std::mem::swap(mine, children),
            Kind::Leaf => {}
        }
    }
    /// Containers stretch; content centres. This is what `Align::Stretch`
    /// consults.
    pub fn is_container(&self) -> bool {
        !matches!(self.kind, Kind::Leaf | Kind::Content(_))
    }
    /// Mutable spacing for retained animation of a coupled shape gap.
    pub fn gap_mut(&mut self) -> &mut Spacing {
        &mut self.gap
    }
    pub fn gap(mut self, gap: impl Into<Spacing>) -> Self {
        self.gap = gap.into();
        self
    }
    /// The same on all four sides: `.pad(12.0)`, `.pad(M)` or
    /// `.pad(Spacing::step(3.))`. One slot per concept: the last call wins,
    /// whichever spelling it used.
    ///
    /// `.pad((16, 8))` is 16 px left and right, 8 top and bottom; either
    /// axis may be a token instead, `.pad((S, Xs))` or `.pad((M, 4))`, and
    /// scales with the theme. `.pad(Insets { .. })` sets each side.
    ///
    /// ```
    /// use morf_layout::{block, SpacingScale, SpacingToken::*};
    /// let p = block(10, 10).pad((S, 2)).padding(SpacingScale::DEFAULT);
    /// assert_eq!((p.left, p.right, p.top, p.bottom), (8., 8., 2., 2.));
    /// ```
    pub fn pad(mut self, padding: impl Into<Pad>) -> Self {
        let mut y = None;
        match padding.into() {
            Pad::All(Spacing::Px(v)) => {
                self.padding = Insets::all(v);
                self.pad = None;
            }
            Pad::All(scaled) => self.pad = Some(scaled),
            Pad::Axes(Spacing::Px(x), Spacing::Px(v)) => {
                self.padding = Insets::symmetric(x, v);
                self.pad = None;
            }
            Pad::Axes(x, v) => {
                self.pad = Some(x);
                y = Some(v);
            }
            Pad::Insets(i) => {
                self.padding = i;
                self.pad = None;
            }
        }
        // Box only a pair that needs it; clear a stale one without boxing.
        if y.is_some() {
            self.rare_mut().pad_y = y;
        } else if let Some(rare) = &mut self.rare {
            rare.pad_y = None;
        }
        self
    }
    /// What the padding comes to under `scale`.
    pub fn padding(&self, scale: SpacingScale) -> Insets {
        match (self.pad, self.rare().pad_y) {
            (Some(x), Some(y)) => Insets::symmetric(x.resolve(scale), y.resolve(scale)),
            (Some(s), None) => Insets::all(s.resolve(scale)),
            (None, _) => self.padding,
        }
    }
    /// Declared outer size on both axes. `Auto` measures, `Px` fixes, `Pct`
    /// takes a share of the parent: `.size(Len::Pct(50.0), 24.0)`.
    pub fn size(mut self, width: impl Into<Len>, height: impl Into<Len>) -> Self {
        self.width = width.into();
        self.height = height.into();
        self
    }
    /// `width / height`. Fills in whichever axis was left `Auto` -- at measure
    /// from a fixed sibling axis, at arrange from the allocated one.
    pub fn aspect(mut self, ratio: impl Px) -> Self {
        let rare = self.rare_mut();
        rare.aspect = Some(ratio.px());
        rare.aspect_fit = false;
        self
    }
    /// Keep `width / height` inside both offered dimensions, including the
    /// final flex allocation. An unspecified axis follows the other one;
    /// with no offer, the intrinsic size supplies the containing box.
    /// Existing [`Node::aspect`] keeps its width-first behavior.
    pub fn aspect_fit(mut self, ratio: impl Px) -> Self {
        let rare = self.rare_mut();
        rare.aspect = Some(ratio.px());
        rare.aspect_fit = true;
        self
    }
    /// The floor on the width.
    pub fn min_w(mut self, width: impl Px) -> Self {
        self.minimum.width = width.px();
        self
    }
    /// The floor on the height.
    pub fn min_h(mut self, height: impl Px) -> Self {
        self.minimum.height = height.px();
        self
    }
    pub fn min_size(mut self, size: impl Into<Size>) -> Self {
        self.minimum = size.into();
        self
    }
    pub fn max_size(mut self, size: impl Into<Size>) -> Self {
        self.rare_mut().maximum = Some(size.into());
        self
    }
    /// Width: `.w(120)`, `.w(Len::Pct(50.))`.
    pub fn w(mut self, len: impl Into<Len>) -> Self {
        self.width = len.into();
        self
    }
    /// Height: `.h(24)`.
    pub fn h(mut self, len: impl Into<Len>) -> Self {
        self.height = len.into();
        self
    }
    /// Both axes: `.square(32)`.
    pub fn square(self, len: impl Into<Len>) -> Self {
        let l = len.into();
        self.size(l, l)
    }
    /// Centred on both axes.
    pub fn center(self) -> Self {
        self.align(Align::Center).justify(Justify::Center)
    }
    /// Packed at the start of both axes.
    pub fn start(self) -> Self {
        self.align(Align::Start).justify(Justify::Start)
    }
    /// Packed at the end of both axes.
    pub fn end(self) -> Self {
        self.align(Align::End).justify(Justify::End)
    }
    /// Children pushed to the two ends, cross-axis centred.
    pub fn between(self) -> Self {
        self.align(Align::Center).justify(Justify::SpaceBetween)
    }
    /// Equal room around each child (half at the ends), cross-axis centred.
    pub fn around(self) -> Self {
        self.align(Align::Center).justify(Justify::SpaceAround)
    }
    /// Equal room between children and at both ends, cross-axis centred.
    pub fn evenly(self) -> Self {
        self.align(Align::Center).justify(Justify::SpaceEvenly)
    }
    /// Sit at the left. Across a column this is `align_self`; along a row it
    /// is an auto margin on the right, so everything after it is pushed
    /// away -- CSS `margin-right: auto`. In a stack or grid cell it anchors
    /// the x axis only.
    ///
    /// ```
    /// use morf_layout::{block, resolve, row, Size};
    /// let bar = row([block(10, 10).id("a"), block(10, 10).right().id("b")]);
    /// let l = resolve(&bar, Some(Size::new(100., 10.)), Default::default()).unwrap();
    /// assert_eq!(l.frame("b").unwrap().x, 90.);
    /// ```
    pub fn left(self) -> Self {
        self.place_on(0, Align::Start)
    }
    /// Sit at the right; see [`Node::left`].
    pub fn right(self) -> Self {
        self.place_on(0, Align::End)
    }
    /// Centred horizontally; along a row, auto margins on both sides.
    pub fn center_x(self) -> Self {
        self.place_on(0, Align::Center)
    }
    /// Sit at the top; see [`Node::left`].
    pub fn top(self) -> Self {
        self.place_on(1, Align::Start)
    }
    /// Sit at the bottom; see [`Node::left`].
    pub fn bottom(self) -> Self {
        self.place_on(1, Align::End)
    }
    /// Centred vertically; along a column, auto margins on both sides.
    pub fn center_y(self) -> Self {
        self.place_on(1, Align::Center)
    }
    fn place_on(mut self, axis: usize, align: Align) -> Self {
        self.place[axis] = Some(align);
        self
    }
    /// Where this child sits in a stack, overlay or grid cell of `parent`.
    pub(crate) fn cell_anchor(&self, parent: &Self) -> (Align, Align) {
        // A pinned float sizes to its content; anything else takes the
        // parent's cell default.
        let (x, y) = self
            .anchor
            .unwrap_or(crate::measure::float_default(self, parent));
        (self.place[0].unwrap_or(x), self.place[1].unwrap_or(y))
    }
    /// Its cross-axis alignment in a row (`vertical == false`) or column.
    pub(crate) fn cross_align(&self, parent: &Self, vertical: bool) -> Align {
        self.place[usize::from(!vertical)]
            .or(self.align_self)
            .unwrap_or(parent.align)
    }
    /// Auto-margin weights `(before, after)` along a row or column.
    pub(crate) fn auto_margins(&self, vertical: bool) -> (f64, f64) {
        match self.place[usize::from(vertical)] {
            Some(Align::Start) => (0.0, 1.0),
            Some(Align::End) => (1.0, 0.0),
            Some(Align::Center) => (1.0, 1.0),
            _ => (0.0, 0.0),
        }
    }
    /// All of the parent, both axes: `.w(Len::Pct(100.)).h(Len::Pct(100.))`.
    pub fn full(self) -> Self {
        self.size(Len::Pct(100.), Len::Pct(100.))
    }
    /// Full parent width: `.w(Len::Pct(100.))`.
    pub fn full_w(self) -> Self {
        self.w(Len::Pct(100.))
    }
    /// Full parent height: `.h(Len::Pct(100.))`.
    pub fn full_h(self) -> Self {
        self.h(Len::Pct(100.))
    }
    /// Opt out of flex shrinking: `.shrink(0.0)`.
    pub fn fixed(self) -> Self {
        self.shrink(0.0)
    }
    /// Take a share of the surplus, by weight: `.grow(1)`.
    pub fn grow(mut self, weight: impl Px) -> Self {
        self.grow = weight.px();
        self
    }
    /// Start from this main-axis size instead of the measured one, before any
    /// growth or shrink. `basis(0.0)` is the only way to get equal *shares* of
    /// an axis rather than equal shares of the surplus: CSS `flex-basis: 0`,
    /// what `1fr` means.
    pub fn basis(mut self, basis: impl Px) -> Self {
        self.basis = Some(basis.px());
        self
    }
    /// Weight for absorbing a deficit, scaled by basis the way flexbox scales
    /// it. Defaults to 1; `shrink(0.0)` opts out, and `minimum` is the floor
    /// either way.
    pub fn shrink(mut self, weight: impl Px) -> Self {
        self.shrink = weight.px();
        self
    }
    /// `grow(weight).basis(0.0)`: an equal share of the axis per unit of
    /// weight, regardless of what the child measured. CSS `flex: <weight>`.
    pub fn flex(self, weight: impl Px) -> Self {
        self.grow(weight).basis(0)
    }
    /// Override the parent's `align` for this child alone. CSS `align-self`.
    pub fn align_self(mut self, align: Align) -> Self {
        self.align_self = Some(align);
        self
    }
    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }
    pub fn justify(mut self, justify: Justify) -> Self {
        self.justify = justify;
        self
    }
    /// Where this child sits inside a stack or grid cell, per axis. Defaults
    /// to the parent's `align` on both axes, or `justify` for y once that is
    /// set.
    pub fn anchor(mut self, x: Align, y: Align) -> Self {
        self.anchor = Some((x, y));
        self
    }
    /// A nudge from the anchored position. The only coordinates in the system,
    /// and relative ones at that.
    pub fn offset(mut self, dx: impl Px, dy: impl Px) -> Self {
        self.offset = [dx.px(), dy.px()];
        self
    }
    /// Place this node's anchor point at `x`% of the parent's width and `y`%
    /// of its height (its box inside the padding, what [`Len::Pct`] is a
    /// share of): a tick label at a data share of its plot. The point is the
    /// one [`anchor`](Node::anchor) names -- `Start` the leading edge,
    /// `Center` the centre, `End` the trailing edge -- and `Center` on both
    /// axes when no anchor is set. [`offset`](Node::offset) still nudges it
    /// in pixels. Nothing clamps it: at 100% a centred label overhangs, as
    /// an offset does, floats included. Stack, content and float children
    /// and grid cells; a row or column places its in-flow children itself.
    /// `at`, `centered_at` and `centered` replace it.
    ///
    /// ```
    /// use morf_layout::{block, resolve, stack, Align, Size};
    /// let plot = block(200, 100);
    /// let caption = block(20, 10).anchor(Align::Center, Align::End).at_pct(37, 100).id("t");
    /// let l = resolve(&stack([plot, caption]), None, Default::default()).unwrap();
    /// let f = l.frame("t").unwrap();
    /// // Centred on x = 74 (37% of 200), bottom edge on y = 100.
    /// assert_eq!((f.x, f.y), (64., 90.));
    /// ```
    pub fn at_pct(mut self, x: impl Px, y: impl Px) -> Self {
        self.anchor.get_or_insert((Align::Center, Align::Center));
        self.rare_mut().at_pct = Some([x.px(), y.px()]);
        self
    }
    fn clear_pct(&mut self) {
        if let Some(rare) = &mut self.rare {
            rare.at_pct = None;
        }
    }
    /// Turn this node a quarter: it lays itself and its children out in its
    /// own upright space as before, but its parent sees its width and height
    /// swapped (and offers it swapped sizes), so a turned caption in a rail
    /// takes the rail's width as its height. [`Layout::frame`](crate::Layout::frame)
    /// reports the upright box centred on the slot it was given; the scene
    /// rotates it about that centre, which makes what is painted and hit
    /// exactly the slot.
    ///
    /// ```
    /// use morf_layout::{block, resolve, row, Size, Turn};
    /// let l = resolve(&row([block(60, 12).turn(Turn::Ccw).id("word")]).id("rail"),
    ///                 None, Default::default()).unwrap();
    /// // The rail is the word turned: 12 wide, 60 tall.
    /// assert_eq!(l.frame("rail").unwrap().size, Size::new(12., 60.));
    /// // The word's own box stays 60 x 12, centred on that slot.
    /// let f = l.frame("word").unwrap();
    /// assert_eq!((f.x, f.y, f.size), (-24., 24., Size::new(60., 12.)));
    /// ```
    pub fn turn(mut self, turn: Turn) -> Self {
        self.rare_mut().turn = Some(turn);
        self
    }
    /// The quarter turn [`Node::turn`] set, if any.
    pub fn turned(&self) -> Option<Turn> {
        self.rare().turn
    }
    /// Placed `(dx, dy)` from the top-left of the parent's box: `anchor` at
    /// the start of both axes, then `offset`.
    ///
    /// ```
    /// use morf_layout::{block, resolve, stack, Size};
    /// let dot = block(4., 4.).at(10., 20.).id("dot");
    /// let l = resolve(&stack([dot]), Some(Size::new(100., 100.)), Default::default()).unwrap();
    /// assert_eq!((l.frame("dot").unwrap().x, l.frame("dot").unwrap().y), (10., 20.));
    /// ```
    pub fn at(mut self, dx: impl Px, dy: impl Px) -> Self {
        self.anchor = Some((Align::Start, Align::Start));
        self.clear_pct();
        self.offset(dx, dy)
    }
    /// Centred in the parent's box, then nudged by `(dx, dy)`.
    pub fn centered_at(mut self, dx: impl Px, dy: impl Px) -> Self {
        self.anchor = Some((Align::Center, Align::Center));
        self.clear_pct();
        self.offset(dx, dy)
    }
    /// Centred in the parent's box (a stack or grid cell).
    ///
    /// ```
    /// use morf_layout::{block, resolve, stack, Size};
    /// let dot = block(4, 4).centered().id("dot");
    /// let l = resolve(&stack([dot]), Some(Size::new(100., 100.)), Default::default()).unwrap();
    /// assert_eq!(l.frame("dot").unwrap().x, 48.);
    /// ```
    pub fn centered(mut self) -> Self {
        self.anchor = Some((Align::Center, Align::Center));
        self.offset = [0.0, 0.0];
        self.clear_pct();
        self
    }
    /// Let the children overflow the main axis behind a clip. The node's
    /// floor on that axis drops to its padding, so it can be squeezed. A
    /// stack has no main axis and overflows on both.
    pub fn scroll(mut self) -> Self {
        self.scroll = true;
        self.clip = true;
        self
    }
    /// Clip the children to this node's outline.
    pub fn clip(mut self) -> Self {
        self.clip = true;
        self
    }
    /// How far the children are slid, in pixels; the runtime sets this.
    pub fn scrolled(mut self, x: impl Px, y: impl Px) -> Self {
        self.scrolled = [x.px(), y.px()];
        self
    }
    /// Place this node against another node by name rather than inside its
    /// own parent: see [`Pin`]. Implies [`float`](Node::float), and the
    /// position is absolute, so the parent's padding and alignment no longer
    /// apply. Keep [`offset`](Node::offset) for a nudge no region can name.
    ///
    /// ```
    /// use morf_layout::{block, stack, resolve, Area, Pin, Size};
    /// let menu = block(10., 20.).pin(Pin::to("field").area(Area::Bottom).match_width()).id("m");
    /// let l = resolve(&stack([block(90., 24.).id("field"), menu]),
    ///                 Some(Size::new(200., 200.)), Default::default()).unwrap();
    /// assert_eq!(l.frame("m").unwrap().size.width, 90.);
    /// ```
    pub fn pin(mut self, pin: Pin) -> Self {
        self.rare_mut().pin = Some(pin);
        self.float()
    }
    /// Pin this node to the leading edge of the enclosing
    /// [`scroll`](Node::scroll) viewport -- the top of a scrolling column, the
    /// start of a scrolling row -- while its section is still in view. The
    /// section is this node's own parent, so a header in a section column
    /// rides at the edge until its section ends and then is pushed off by the
    /// next one, CSS `position: sticky`. It keeps its slot in the flow, unlike
    /// a float, and with no scrolling ancestor it does nothing.
    ///
    /// ```
    /// use morf_layout::{col, block, resolve, Size};
    /// let section = |k: &str| col([block(80., 20.).id(k).sticky(), block(80., 200.)]);
    /// let header_y = |dy: f64| {
    ///     let list = col([section("a"), section("b")]).scroll().scrolled(0., dy);
    ///     let l = resolve(&list, Some(Size::new(80., 100.)), Default::default()).unwrap();
    ///     l.frame("a").unwrap().y
    /// };
    /// // Held at the top while its section runs, then pushed off by its end.
    /// assert_eq!((header_y(0.), header_y(50.), header_y(210.)), (0., 0., -10.));
    /// ```
    pub fn sticky(mut self) -> Self {
        self.sticky = true;
        self
    }
    /// Take this node out of flow: see the `float` field.
    pub fn float(mut self) -> Self {
        self.float = true;
        if let Some(rare) = &mut self.rare {
            rare.underlay = false;
            rare.overlay = false;
        }
        self
    }
    /// Decorate the parent's content box below its normal children without
    /// contributing to the parent's intrinsic size. Unlike a float, this
    /// child stays inside ancestor clips and paints before its siblings.
    /// Use `Len::Pct(100.)` on either axis to follow the foreground's final size;
    /// ordinary alignment, offsets and explicit dimensions still apply.
    pub fn underlay(mut self) -> Self {
        self.float = true;
        let rare = self.rare_mut();
        rare.underlay = true;
        rare.overlay = false;
        rare.pin = None;
        self
    }
    /// Decorate the parent's content box above its normal children without
    /// contributing to its intrinsic size or escaping ancestor clipping.
    /// Like [`Node::underlay`], final foreground geometry is offered to this
    /// child. Unlike [`Node::float`], it paints locally, after the siblings.
    pub fn overlay(mut self) -> Self {
        self.float = true;
        let rare = self.rare_mut();
        rare.underlay = false;
        rare.overlay = true;
        rare.pin = None;
        self
    }
    /// Let a row or column break into lines when its children overflow the
    /// main axis. Lines stack on the cross axis with the same `gap`, unless
    /// [`Node::line_gap`] says otherwise.
    pub fn wrap(mut self) -> Self {
        self.wrap = true;
        self
    }
    /// The gap between the lines of a [`Node::wrap`]ped row or column, and
    /// between a grid's rows: CSS `row-gap` beside `gap`'s `column-gap`, so
    /// wrapped chips can sit 8 apart and their lines 6.
    ///
    /// ```
    /// use morf_layout::{resolve, Node, Size};
    /// let chips = Node::<()>::row((0..4).map(|i| Node::block(40., 20.).id(format!("c{i}"))))
    ///     .gap(8.)
    ///     .line_gap(2.)
    ///     .wrap();
    /// let l = resolve(&chips, Some(Size::new(100., 100.)), Default::default()).unwrap();
    /// assert_eq!(l.frame("c2").unwrap().y, 22.);
    /// ```
    pub fn line_gap(mut self, gap: impl Into<Spacing>) -> Self {
        self.rare_mut().line_gap = Some(gap.into());
        self
    }
    /// How many grid columns this cell takes, clamped to the column count.
    /// Use explicit column tracks instead of equal-width columns. The track
    /// count becomes the grid's column count. An empty list is invalid;
    /// `min_col` and explicit tracks cannot be combined.
    pub fn grid_tracks(mut self, tracks: impl IntoIterator<Item = crate::GridTrack>) -> Self {
        let tracks: Vec<_> = tracks.into_iter().collect();
        if let Kind::Grid { cols, .. } = &mut self.kind {
            *cols = tracks.len();
        }
        self.rare_mut().grid_tracks = Some(tracks);
        self
    }

    /// Explicit row tracks; rows beyond this list use `GridTrack::Auto`.
    /// Without explicit columns, columns retain equal fractional sizing.
    pub fn grid_rows(mut self, tracks: impl IntoIterator<Item = crate::GridTrack>) -> Self {
        self.rare_mut().grid_rows = Some(tracks.into_iter().collect());
        self
    }

    /// Place a grid item at a zero-based column and row. Explicit items reserve
    /// cells before automatic items. Overlap between explicit items is allowed;
    /// a position outside the declared columns is invalid.
    pub fn grid_at(mut self, column: usize, row: usize) -> Self {
        self.rare_mut().grid_position = Some([column, row]);
        self
    }

    /// Span adjacent grid rows. Automatic placement skips occupied cells.
    pub fn grid_row_span(mut self, rows: usize) -> Self {
        self.rare_mut().grid_row_span = rows.max(1);
        self
    }

    pub fn span(mut self, cols: usize) -> Self {
        self.span = cols.max(1);
        self
    }
    /// Grids only: CSS `repeat(auto-fit, minmax(px, 1fr))`. The declared
    /// column count becomes a ceiling, and the grid drops columns until each
    /// one is at least `px` wide. One primitive covers most reflow: the same
    /// tree is three columns in a wide window and one in a thin one. A
    /// hugging grid -- a modal, a popover, anything offered no width -- has
    /// nothing to drop columns against, so it keeps its count and widens
    /// itself to the minimum instead of squeezing a column under it. A
    /// dropped count balances its rows: six cells that fit four across wrap
    /// three and three, never four and a straggling two.
    ///
    /// ```
    /// use morf_layout::{grid, block, resolve, Size};
    /// let cells = (0..6).map(|i| block(20., 20.).id(format!("c{i}")));
    /// let g = grid(3, cells).gap(10.).min_col(120.).id("g");
    /// let cols = |w: f64| {
    ///     let l = resolve(&g, Some(Size::new(w, 300.)), Default::default()).unwrap();
    ///     (0..6).filter(|i| l.frame(&format!("c{i}")).unwrap().y == l.frame("c0").unwrap().y).count()
    /// };
    /// assert_eq!((cols(800.), cols(260.), cols(240.)), (3, 2, 1));
    /// // Six cells, room for four: two even rows of three.
    /// let g = grid(6, (0..6).map(|i| block(20., 20.).id(format!("c{i}")))).min_col(100.).id("g");
    /// let l = resolve(&g, Some(Size::new(400., 300.)), Default::default()).unwrap();
    /// assert_eq!(l.frame("c3").unwrap().x, l.frame("c0").unwrap().x);
    /// ```
    pub fn min_col(mut self, px: impl Px) -> Self {
        self.rare_mut().min_col = Some(px.px());
        self
    }
    /// Place this child as if it were declared at `order`; its frame keeps
    /// its declaration slot, so a tree walk still lines up.
    pub fn order(mut self, order: i32) -> Self {
        self.order = order;
        self
    }
    /// Append a child to a container. A block becomes a stack of its own
    /// size holding the child; on a content node the child sits over the
    /// content, as it would on a stack, and the node is at least as big as
    /// its in-flow children.
    pub fn push(mut self, child: Self) -> Self {
        match &mut self.kind {
            Kind::Branch { children, .. }
            | Kind::Overlay(children)
            | Kind::Content(children)
            | Kind::Grid { children, .. }
            | Kind::Fits(children) => children.push(child),
            Kind::Leaf => self.kind = Kind::Overlay(vec![child]),
        }
        self
    }
    pub fn is_scroll(&self) -> bool {
        self.scroll
    }
    pub fn is_clip(&self) -> bool {
        self.clip
    }
    pub fn is_float(&self) -> bool {
        self.float
    }
    /// Whether this out-of-flow child stays below siblings in their clip.
    pub fn is_underlay(&self) -> bool {
        self.float && self.rare().underlay
    }
    /// Whether this out-of-flow child stays above siblings in their clip.
    pub fn is_overlay(&self) -> bool {
        self.float && self.rare().overlay
    }
    /// Whether [`Node::sticky`] was called: the scene walk asks, because a
    /// sticky child paints after the siblings that scroll under it.
    ///
    /// ```
    /// use morf_layout::block;
    /// assert!(block(10., 10.).sticky().is_sticky());
    /// assert!(!block(10., 10.).is_sticky());
    /// ```
    pub fn is_sticky(&self) -> bool {
        self.sticky
    }
    pub fn scroll_offset(&self) -> [f64; 2] {
        self.scrolled
    }
    /// The main axis of a branch, if any: `true` for a column.
    pub fn vertical(&self) -> Option<bool> {
        match self.kind {
            Kind::Branch { vertical, .. } => Some(vertical),
            _ => None,
        }
    }
    /// The declared length on one of the *parent's* axes: a turned node's
    /// height is its parent's width.
    pub(crate) fn len(&self, vertical: bool) -> Len {
        if vertical == self.rare().turn.is_some() {
            self.width
        } else {
            self.height
        }
    }
    /// The maximum as the parent sees it: swapped for a turned node.
    pub(crate) fn outer_max(&self) -> Option<Size> {
        let max = self.rare().maximum?;
        Some(if self.rare().turn.is_some() {
            Size::new(max.height, max.width)
        } else {
            max
        })
    }
}

pub fn block(width: impl Into<Len>, height: impl Into<Len>) -> Node {
    Node::block(width, height)
}
pub fn row(children: impl IntoIterator<Item = Node>) -> Node {
    Node::row(children)
}
pub fn col(children: impl IntoIterator<Item = Node>) -> Node {
    Node::col(children)
}
pub fn stack(children: impl IntoIterator<Item = Node>) -> Node {
    Node::stack(children)
}
pub fn grid(cols: usize, children: impl IntoIterator<Item = Node>) -> Node {
    Node::grid(cols, children)
}
/// See [`Node::fits`].
pub fn fits(candidates: impl IntoIterator<Item = Node>) -> Node {
    Node::fits(candidates)
}
