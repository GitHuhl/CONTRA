//! Pointer interaction over MORF geometry.
//!
//! This is the part of an immediate-mode toolkit that is genuinely load-bearing
//! and is not drawing: deciding *what is under the pointer* and *what that
//! means*. In a synth plugin's editor, `ui.painter()` is called 204 times and
//! `ui.interact()` 19 -- the painter is replaceable by Vello, this is not.
//!
//! Two pieces, deliberately separate:
//!
//! * [`Hit`] is geometry. It answers "which target is at this point" against
//!   the same Bezier paths the renderer fills, so hover cannot disagree with
//!   what you can see. Bounding-box hit tests always disagree at the corners,
//!   which is exactly where MORF spends its effort.
//! * [`Interaction`] is state across frames: pointer capture, click versus
//!   drag, and which target is held. It touches no geometry at all and is
//!   tested without a GPU or a window.
//!
//! Coordinates are scene units. If the scene is drawn under a transform, apply
//! its inverse to the pointer before calling -- there is no transform here on
//! purpose, because only the caller knows which of several scenes was clicked.
#![forbid(unsafe_code)]

pub use morf_geometry::{Point, Vec2};

use morf_layout::Id;
use rustc_hash::FxHashMap as HashMap;
use std::sync::{Arc, OnceLock};

use morf_geometry::kurbo::{self, BezPath, Rect, Shape as _};
use morf_geometry::{Error, Path, PathCommand};

/// How far the pointer may travel between press and release and still count as
/// a click. Past this, the gesture is a drag and [`Response::clicked`] never
/// fires. Four scene units is tight enough not to swallow a deliberate drag and
/// loose enough to survive a shaky hand on a trackpad.
pub const DRAG_THRESHOLD: f64 = 4.0;

struct Target {
    id: Id,
    /// Which of the target's own shapes this is, for a canvas that named
    /// its draws. `None` for an ordinary surface.
    tag: Option<Arc<str>>,
    /// Local to `at`; shared by every target of the same `Arc`.
    path: Arc<Converted>,
    at: Vec2,
    /// The nearest clipping ancestor's rect: outside it, the target is not
    /// drawn, so it must not respond either.
    clip: Option<Rect>,
    /// Cached exact clipping contours, outermost first, each local to its
    /// offset. Pointer queries only run winding tests over these
    /// already-converted paths.
    clip_paths: Clips,
}

/// Converted clip contours, each with its offset.
type Clips = Arc<[(Arc<Converted>, Vec2)]>;

/// A path as the queries want it.
struct Converted {
    /// Made on the first query that gets past `bounds`: a map is rebuilt
    /// every frame a shape changes, and the pointer is over few of them.
    path: OnceLock<BezPath>,
    source: Option<Arc<Path>>,
    /// Cheap reject. Most pointer positions miss most targets, and a winding
    /// number costs a walk over every segment.
    bounds: Rect,
}
impl Converted {
    fn new(path: &Path) -> Result<Arc<Self>, Error> {
        let path = morf_geometry::bez_path(path, morf_geometry::ARC_TOLERANCE)?;
        Ok(Arc::new(Self {
            bounds: path.bounding_box(),
            path: path.into(),
            source: None,
        }))
    }
    /// Validated now, so a malformed shape still fails at registration, and
    /// bounded by its control points and arc circles, which hold the curve.
    fn lazy(path: &Arc<Path>) -> Result<Arc<Self>, Error> {
        path.validate(250_000)?;
        let mut b: Option<Rect> = None;
        let mut add = |p: Point, r: f64| {
            let r = Rect::new(p.x - r, p.y - r, p.x + r, p.y + r);
            b = Some(b.map_or(r, |b| b.union(r)));
        };
        for c in &path.commands {
            match *c {
                PathCommand::MoveTo(p) | PathCommand::LineTo(p) => add(p, 0.),
                PathCommand::CubicTo(a, b, p) => [a, b, p].into_iter().for_each(|p| add(p, 0.)),
                PathCommand::ArcTo(a) => add(a.center, a.radius),
                PathCommand::Close => {}
            }
        }
        Ok(Arc::new(Self {
            path: OnceLock::new(),
            source: Some(path.clone()),
            bounds: b.unwrap_or(Rect::ZERO),
        }))
    }
    fn path(&self) -> &BezPath {
        self.path.get_or_init(|| {
            let p = self.source.as_deref().expect("an eager path is set");
            // Validated when made, so this cannot fail.
            morf_geometry::bez_path(p, morf_geometry::ARC_TOLERANCE).unwrap_or_default()
        })
    }
    fn winds(&self, q: kurbo::Point) -> bool {
        self.bounds.contains(q) && self.path().winding(q) != 0
    }
}

/// The targets under the pointer, in paint order.
///
/// Push in the order you draw: later entries sit on top and win ties.
#[derive(Default)]
pub struct Hit {
    targets: Vec<Target>,
    /// The scene shares one `Arc<[Arc<Path>]>` among all descendants of a clip.
    /// Cache its Bézier conversion by slice identity so tagged draws on one
    /// surface do not repeat validation or curve conversion.
    clip_cache: HashMap<(usize, usize), Clips>,
    /// Previous frame's lists, reused when slice identity changes but contours
    /// and offsets do not. The buffer retains capacity, never old frame keys.
    clip_spares: Vec<Clips>,
    /// Placed paths' conversions by their `Arc`, which the entry holds so
    /// the address stays its own, and whether this build used it: kept
    /// across [`Hit::clear`], so a rebuilt map converts only new shapes.
    placed: HashMap<usize, (Arc<Path>, Arc<Converted>, bool)>,
}

impl Hit {
    /// Add a target. The path is converted once, here, rather than per query.
    ///
    /// Returns the same error the renderer would: if geometry is malformed it
    /// is better to fail at registration than to leave a region silently dead.
    pub fn push(&mut self, id: impl Into<Id>, path: &Path) -> Result<(), Error> {
        self.push_clipped(id, path, None)
    }

    /// Add a target clipped to `clip`: a point outside that rectangle misses,
    /// however the path winds. This is what makes a scrolled row stop
    /// responding once it has slid out of its viewport.
    pub fn push_clipped(
        &mut self,
        id: impl Into<Id>,
        path: &Path,
        clip: Option<Rect>,
    ) -> Result<(), Error> {
        self.push_clipped_paths(id, path, clip, None)
    }

    /// Add a target clipped by the exact contours of all its clipping
    /// ancestors. The paths are converted once while the hit map is built,
    /// never during pointer queries.
    pub fn push_clipped_paths(
        &mut self,
        id: impl Into<Id>,
        path: &Path,
        clip: Option<Rect>,
        clips: Option<&[Arc<Path>]>,
    ) -> Result<(), Error> {
        let clips = self.bez_clips(clips)?;
        self.add(
            id.into(),
            None,
            Converted::new(path)?,
            Vec2::ZERO,
            clip,
            clips,
        )
    }

    /// Add one named shape of a target: a canvas's drawn ring, a knot, a
    /// cable. The gesture is still the node's -- `id` is what
    /// [`Hit::at`] reports -- and `tag` says which shape it landed on.
    ///
    /// ```
    /// # use morf_geometry::{Path, Point};
    /// # use morf_input::Hit;
    /// let square = [(0., 0.), (10., 0.), (10., 10.), (0., 10.)];
    /// let path = Path::polyline(square.map(|(x, y)| Point::new(x, y)), true);
    /// let mut hit = Hit::default();
    /// hit.push_tagged("plot", "knot-0", &path, None).unwrap();
    /// assert_eq!(hit.at_tagged(Point::new(5., 5.)), Some(("plot", Some("knot-0"))));
    /// assert_eq!(hit.at(Point::new(50., 5.)), None);
    /// ```
    pub fn push_tagged(
        &mut self,
        id: impl Into<Id>,
        tag: impl Into<Arc<str>>,
        path: &Path,
        clip: Option<Rect>,
    ) -> Result<(), Error> {
        self.push_tagged_paths(id, tag, path, clip, None)
    }

    /// Add a named shape with the exact contours of all its clipping
    /// ancestors. This is the tagged counterpart to
    /// [`Hit::push_clipped_paths`].
    pub fn push_tagged_paths(
        &mut self,
        id: impl Into<Id>,
        tag: impl Into<Arc<str>>,
        path: &Path,
        clip: Option<Rect>,
        clips: Option<&[Arc<Path>]>,
    ) -> Result<(), Error> {
        let clips = self.bez_clips(clips)?;
        let path = Converted::new(path)?;
        self.add(id.into(), Some(tag.into()), path, Vec2::ZERO, clip, clips)
    }

    /// Add a target, or with `tag` one named shape of it, whose `path` is
    /// local to `at` and whose clips are each local to their own offset: a
    /// scene surface as it resolved. The pointer is moved into the path's
    /// space instead of the path into the scene's, and each `Arc` converts
    /// once, however many targets share it and however many maps since.
    ///
    /// ```
    /// # use std::sync::Arc;
    /// # use morf_geometry::{Path, Point};
    /// # use morf_input::Hit;
    /// let square = [(0., 0.), (10., 0.), (10., 10.), (0., 10.)];
    /// let path = Arc::new(Path::polyline(square.map(|(x, y)| Point::new(x, y)), true));
    /// let mut hit = Hit::default();
    /// hit.push_placed("a", None, &path, Point::new(100., 0.), None, None).unwrap();
    /// assert_eq!(hit.at(Point::new(105., 5.)), Some("a"));
    /// assert_eq!(hit.at(Point::new(5., 5.)), None);
    /// ```
    pub fn push_placed(
        &mut self,
        id: impl Into<Id>,
        tag: Option<Arc<str>>,
        path: &Arc<Path>,
        at: Point,
        clip: Option<Rect>,
        clips: Option<&[(Arc<Path>, Point)]>,
    ) -> Result<(), Error> {
        let clips = self.cache_placed_clips(clips)?;
        let path = self.converted(path)?;
        self.add(id.into(), tag, path, at.to_vec2(), clip, clips)
    }

    /// Cache this frame's exact ancestor clips for frame-based wheel queries.
    /// Old list identities are discarded; path conversions remain reusable.
    pub fn prepare_clips<'a>(
        &mut self,
        lists: impl IntoIterator<Item = &'a [(Arc<Path>, Point)]>,
    ) -> Result<(), Error> {
        self.clip_spares.clear();
        if self.clip_cache.len() <= 64 {
            self.clip_spares
                .extend(self.clip_cache.drain().map(|(_, clips)| clips));
        } else {
            self.clip_cache.clear();
        }
        for clips in lists {
            self.cache_placed_clips(Some(clips))?;
        }
        Ok(())
    }

    /// Prepare exact ancestor clip contours once for frame-based queries,
    /// including unnamed scrollers that are not gesture targets.
    fn cache_placed_clips(&mut self, clips: Option<&[(Arc<Path>, Point)]>) -> Result<Clips, Error> {
        let clips = match clips.filter(|c| !c.is_empty()) {
            None => Arc::from([]),
            Some(list) => {
                let key = (list.as_ptr() as usize, list.len());
                if let Some(c) = self.clip_cache.get(&key) {
                    c.clone()
                } else {
                    // ponytail: search at most 64 prior lists; index contours
                    // if large scenes need allocation-free clip registration.
                    if self.clip_cache.len() >= 64 {
                        self.clip_spares.clear();
                    }
                    let c: Clips = if let Some(c) = self.clip_spares.iter().find(|clips| {
                        clips.len() == list.len()
                            && clips.iter().zip(list).all(|((c, at), (p, offset))| {
                                *at == offset.to_vec2()
                                    && c.source
                                        .as_ref()
                                        .is_some_and(|source| Arc::ptr_eq(source, p) || source == p)
                            })
                    }) {
                        c.clone()
                    } else {
                        list.iter()
                            .map(|(p, o)| Ok((self.converted(p)?, o.to_vec2())))
                            .collect::<Result<Vec<_>, Error>>()?
                            .into()
                    };
                    self.clip_cache.insert(key, c.clone());
                    c
                }
            }
        };
        Ok(clips)
    }

    /// Test only a registered clip stack, without requiring this node to be
    /// the topmost hit target. Parents can receive wheel over their children.
    pub fn inside_clips(
        &self,
        p: Point,
        clip: Option<Rect>,
        clips: Option<&[(Arc<Path>, Point)]>,
    ) -> bool {
        p.x.is_finite()
            && p.y.is_finite()
            && clip.is_none_or(|b| b.contains(p))
            && clips.filter(|c| !c.is_empty()).is_none_or(|list| {
                self.clip_cache
                    .get(&(list.as_ptr() as usize, list.len()))
                    .is_some_and(|clips| clips.iter().all(|(c, at)| c.winds(p - *at)))
            })
    }

    /// Empty the map for a rebuild, keeping the conversions the last build
    /// used for [`Hit::push_placed`] to find again.
    pub fn clear(&mut self) {
        self.targets.clear();
        self.clip_cache.clear();
        self.placed.retain(|_, e| std::mem::take(&mut e.2));
    }

    fn converted(&mut self, path: &Arc<Path>) -> Result<Arc<Converted>, Error> {
        let key = Arc::as_ptr(path) as usize;
        if let Some(e) = self.placed.get_mut(&key) {
            e.2 = true;
            return Ok(e.1.clone());
        }
        let c = Converted::lazy(path)?;
        self.placed.insert(key, (path.clone(), c.clone(), true));
        Ok(c)
    }

    fn add(
        &mut self,
        id: Id,
        tag: Option<Arc<str>>,
        path: Arc<Converted>,
        at: Vec2,
        clip: Option<Rect>,
        clip_paths: Clips,
    ) -> Result<(), Error> {
        self.targets.push(Target {
            id,
            tag,
            path,
            at,
            clip,
            clip_paths,
        });
        Ok(())
    }

    fn bez_clips(&mut self, paths: Option<&[Arc<Path>]>) -> Result<Clips, Error> {
        let Some(paths) = paths.filter(|paths| !paths.is_empty()) else {
            return Ok(Arc::from([]));
        };
        let key = (paths.as_ptr() as usize, paths.len());
        if let Some(clips) = self.clip_cache.get(&key) {
            return Ok(clips.clone());
        }
        let clips: Arc<[_]> = paths
            .iter()
            .map(|path| Ok((Converted::new(path)?, Vec2::ZERO)))
            .collect::<Result<Vec<_>, Error>>()?
            .into();
        self.clip_cache.insert(key, clips.clone());
        Ok(clips)
    }

    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    /// The topmost target containing `p`, or `None`.
    ///
    /// Non-zero, matching the renderer: `vello_common` fills non-zero by
    /// default, and `morf-geometry` normalises every ring it emits -- exteriors
    /// wound positive, holes negative -- so a point in a counter is outside
    /// under either rule. Non-zero is the one that also survives geometry
    /// nobody normalised, which is what a run of glyph outlines is.
    pub fn at(&self, p: Point) -> Option<&str> {
        self.at_tagged(p).map(|(id, _)| id)
    }

    /// [`Hit::at`], plus which of that target's shapes was hit when it was
    /// pushed with [`Hit::push_tagged`].
    ///
    /// ```
    /// # use morf_geometry::{Path, Point};
    /// # use morf_input::Hit;
    /// let mut hit = Hit::default();
    /// let square = [(0., 0.), (10., 0.), (10., 10.), (0., 10.)];
    /// hit.push("plain", &Path::polyline(square.map(|(x, y)| Point::new(x, y)), true)).unwrap();
    /// assert_eq!(hit.at_tagged(Point::new(5., 5.)), Some(("plain", None)));
    /// ```
    pub fn at_tagged(&self, p: Point) -> Option<(&str, Option<&str>)> {
        self.at_tagged_with(p, |_, _, _| None)
    }

    /// Override only final containment. Broad bounds, paint order and the exact
    /// ancestor clip stack are still enforced. `None` uses the ordinary path.
    pub fn at_tagged_with(
        &self,
        p: Point,
        contains: impl Fn(&str, Option<&str>, Point) -> Option<bool>,
    ) -> Option<(&str, Option<&str>)> {
        if !(p.x.is_finite() && p.y.is_finite()) {
            return None;
        }
        let q = p;
        let inside = |c: &Option<Rect>| {
            c.is_none_or(|b| p.x >= b.x0 && p.x <= b.x1 && p.y >= b.y0 && p.y <= b.y1)
        };
        self.targets
            .iter()
            .rev()
            .find(|t| {
                inside(&t.clip)
                    && t.path.bounds.contains(q - t.at)
                    && t.clip_paths.iter().all(|(c, at)| c.winds(q - *at))
                    && contains(&t.id, t.tag.as_deref(), p)
                        .unwrap_or_else(|| t.path.path().winding(q - t.at) != 0)
            })
            .map(|t| (&*t.id, t.tag.as_deref()))
    }
}

/// How much of a drag a gesture keeps while the fine modifier is held.
/// A synth editor's fine-drag scale: a tenth, which is the difference between
/// "somewhere near 3 kHz" and "3 kHz".
pub const FINE_DRAG: f64 = 0.1;

/// A pointer button. Primary is the one a click means; secondary opens a
/// menu or resets a parameter; middle is the pan grab.
///
/// ```
/// # use morf_input::{Button, Buttons};
/// assert!(Buttons::default().set(Button::Secondary, true).contains(Button::Secondary));
/// ```
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    #[default]
    Primary,
    Secondary,
    Middle,
}

impl Button {
    /// In press-priority order: two buttons going down on one frame are read
    /// as the first of these.
    const ALL: [Self; 3] = [Self::Primary, Self::Secondary, Self::Middle];

    const fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// Which buttons are down this frame. A set rather than a field per button,
/// so a fourth one costs a constant and nothing else.
///
/// ```
/// # use morf_input::{Button, Buttons};
/// let b = Buttons::default().set(Button::Primary, true);
/// assert!(b.contains(Button::Primary) && !b.contains(Button::Middle));
/// assert!(Buttons::default().is_empty());
/// ```
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Buttons(u8);

impl Buttons {
    /// The primary button alone -- what a host reports for an ordinary click.
    ///
    /// ```
    /// # use morf_input::{Button, Buttons};
    /// assert!(Buttons::PRIMARY.contains(Button::Primary));
    /// ```
    pub const PRIMARY: Self = Self(Button::Primary.bit());

    /// Whether `b` is down.
    ///
    /// ```
    /// # use morf_input::{Button, Buttons};
    /// assert!(!Buttons::PRIMARY.contains(Button::Secondary));
    /// ```
    #[must_use]
    pub const fn contains(self, b: Button) -> bool {
        self.0 & b.bit() != 0
    }

    /// The set with `b` added or removed. Hosts report one button at a time,
    /// so this is the shape an event handler wants.
    ///
    /// ```
    /// # use morf_input::{Button, Buttons};
    /// let b = Buttons::PRIMARY.set(Button::Primary, false);
    /// assert!(b.is_empty());
    /// ```
    #[must_use]
    pub const fn set(self, b: Button, down: bool) -> Self {
        Self(if down {
            self.0 | b.bit()
        } else {
            self.0 & !b.bit()
        })
    }

    /// Whether no button is down.
    ///
    /// ```
    /// # use morf_input::Buttons;
    /// assert!(Buttons::default().is_empty());
    /// ```
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// One frame of raw pointer state. Whatever the windowing layer reports.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct PointerInput {
    /// `None` when the pointer left the surface entirely.
    pub pos: Option<Point>,
    pub buttons: Buttons,
    /// The modifiers held *now*, which is not the same question as the
    /// modifiers held at the press: a fine drag reads this one.
    pub mods: Mods,
}

/// A key the host reports, already interpreted: a printable character, one
/// of the editing keys a text field has to handle, or one of the keys only
/// a shortcut ever wants.
///
/// ```
/// # use morf_input::Key;
/// assert_eq!(Key::Function(1), Key::Function(1));
/// assert_ne!(Key::Function(1), Key::Function(2));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    /// The space bar as a *key*: the character also arrives as typed text,
    /// so a field inserts it from there and a shortcut reads it here.
    Space,
    PageUp,
    PageDown,
    /// `F1` is `Function(1)`. One variant rather than twelve, because a
    /// shortcut table compares the number.
    Function(u8),
}

impl Key {
    /// The named key a W3C `KeyboardEvent.key` value stands for: the one
    /// keymap every host shares. keyboard-types' `Key` (baseview) prints
    /// this name, and winit's `NamedKey` variants are named after it.
    /// Characters are not names: they arrive as [`Key::Char`] or text.
    ///
    /// ```
    /// # use morf_input::Key;
    /// assert_eq!(Key::from_name("ArrowLeft"), Some(Key::Left));
    /// assert_eq!(Key::from_name("F12"), Some(Key::Function(12)));
    /// assert_eq!(Key::from_name("F0"), None);
    /// assert_eq!(Key::from_name("CapsLock"), None);
    /// ```
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "Enter" => Self::Enter,
            "Escape" => Self::Escape,
            "Tab" => Self::Tab,
            "Backspace" => Self::Backspace,
            "Delete" => Self::Delete,
            "ArrowLeft" => Self::Left,
            "ArrowRight" => Self::Right,
            "ArrowUp" => Self::Up,
            "ArrowDown" => Self::Down,
            "Home" => Self::Home,
            "End" => Self::End,
            "PageUp" => Self::PageUp,
            "PageDown" => Self::PageDown,
            // W3C's space bar is the character " "; winit names it.
            "Space" => Self::Space,
            _ => {
                let n: u8 = name.strip_prefix('F')?.parse().ok()?;
                return (1..=24).contains(&n).then_some(Self::Function(n));
            }
        })
    }

    /// [`Key::from_name`] of a name a host formats (winit's `Debug`,
    /// keyboard-types' `Display`), written into a stack buffer, not a
    /// `String`: a key event allocates nothing. A name too long for any key
    /// MORF knows is `None`.
    ///
    /// ```
    /// # use morf_input::Key;
    /// assert_eq!(Key::from_fmt(format_args!("{}", "PageDown")), Some(Key::PageDown));
    /// assert_eq!(Key::from_fmt(format_args!("{}", "AudioVolumeMute")), None);
    /// ```
    pub fn from_fmt(name: std::fmt::Arguments<'_>) -> Option<Self> {
        struct Buf([u8; 16], usize);
        impl std::fmt::Write for Buf {
            fn write_str(&mut self, s: &str) -> std::fmt::Result {
                let end = self.1 + s.len();
                self.0
                    .get_mut(self.1..end)
                    .ok_or(std::fmt::Error)?
                    .copy_from_slice(s.as_bytes());
                self.1 = end;
                Ok(())
            }
        }
        let mut buf = Buf([0; 16], 0);
        std::fmt::write(&mut buf, name).ok()?;
        Self::from_name(std::str::from_utf8(&buf.0[..buf.1]).ok()?)
    }
}

/// The modifier keys held. Shared by [`KeyPress`] and [`PointerInput`]: a
/// gesture and a shortcut ask the same question.
///
/// ```
/// # use morf_input::Mods;
/// let fine = Mods { shift: true, ..Mods::default() };
/// assert!(fine.shift && !fine.alt);
/// ```
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub cmd: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyPress {
    pub key: Key,
    pub mods: Mods,
}

/// What the platform's input method reported. Mirrors winit's `Ime`: a
/// preedit is the text being composed and is *not* part of the field's value;
/// only `Commit` inserts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ime {
    Enabled,
    /// The composing text and, in bytes into it, the cursor range the IME
    /// wants shown. `None` hides the cursor; an empty string clears. The
    /// range comes straight off the platform: it is not trusted to fall on
    /// char boundaries, and whoever consumes it must check.
    Preedit {
        text: String,
        cursor: Option<(usize, usize)>,
    },
    /// A native replacement selection in UTF-8 bytes of the displayed edit
    /// buffer. Ordered with Commit/Preedit events in the same input batch.
    Selection(std::ops::Range<usize>),
    Commit(String),
    Disabled,
}

/// One frame of everything the host saw: pointer, wheel, keys, and the text
/// the platform's input method produced. `PointerInput` converts into one, so
/// a caller with no keyboard passes the pointer alone.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Input {
    pub pointer: PointerInput,
    /// Scroll delta in scene units, positive right and down.
    pub wheel: Vec2,
    pub keys: Vec<KeyPress>,
    /// Composed text this frame -- not derivable from `keys`, which is why
    /// both exist.
    pub text: String,
    /// The host's clipboard contents, read *because* a paste key arrived this
    /// frame. `None` otherwise: nothing here reads the clipboard speculatively,
    /// and a field must not paste stale bytes it was handed last frame.
    pub clipboard: Option<String>,
    /// Input-method events since the last frame, in order.
    pub ime: Vec<Ime>,
    /// Pointer positions a host folded into this frame, oldest first, all
    /// before `pointer.pos`: the samples of a fast drag, for a freehand
    /// stroke. Empty when every sample got its own frame.
    pub trail: Vec<Point>,
}
impl From<PointerInput> for Input {
    fn from(pointer: PointerInput) -> Self {
        Self {
            pointer,
            ..Self::default()
        }
    }
}

/// What happened to one target this frame.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Response {
    /// Pointer is over this target and no *other* target is capturing.
    pub hovered: bool,
    /// The press landed this frame.
    pub pressed: bool,
    /// Captured by a press and not yet released, wherever the pointer is now.
    pub held: bool,
    /// The capture ended this frame, click or not.
    pub released: bool,
    /// Pressed and released on this target without exceeding the threshold.
    pub clicked: bool,
    /// Held, and the pointer has moved past the threshold since the press.
    pub dragged: bool,
    /// Pointer movement since the previous frame while dragging. Zero
    /// otherwise, so a caller may add it unconditionally.
    pub drag_delta: Vec2,
    /// A drag started elsewhere is in flight and the pointer is over this
    /// target: highlight yourself, something is about to land.
    pub drop_target: bool,
    /// A drag was released over this target this frame.
    pub dropped_on: bool,
    /// Which button opened the capture, while this target has one.
    pub button: Option<Button>,
    /// The modifiers held now. A fine drag reads these, because letting go of
    /// Shift mid-drag must coarsen the rest of it.
    pub mods: Mods,
    /// The modifiers held when the press landed. A gesture whose *kind* was
    /// chosen at the press -- bend versus move, add versus remove -- reads
    /// these, so releasing Alt halfway does not change what it is doing.
    pub press_mods: Mods,
    /// Pointer travel since the press, zero unless dragging. Distinct from
    /// [`Response::drag_delta`], which is this frame alone.
    pub drag_total: Vec2,
    /// The part of [`Response::drag_total`] travelled while Shift was held,
    /// zero unless dragging. [`Response::drag_travel`] scales it.
    pub drag_shifted: Vec2,
    /// This frame's press was the second of a double click on this target.
    /// [`Interaction`] has no clock, so it never sets this; the runtime that
    /// owns one (`morf::Ui::get`) does.
    pub double_clicked: bool,
    /// The wheel this frame, in scene units (positive right and down), while
    /// the pointer is inside this target's frame. Zero otherwise, so a zoom
    /// may add it unconditionally. Filled in by the runtime, like
    /// [`Response::double_clicked`].
    pub wheel: Vec2,
    /// Enter or Space reached this target while it held the keyboard focus:
    /// the keyboard's click. Filled in by the runtime.
    pub key_activated: bool,
}

/// Which way a drag is mostly going. Returned by [`Response::drag_axis`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
}

impl Response {
    /// This frame's drag movement with `fine` applied while Shift is held --
    /// pass [`FINE_DRAG`] unless the control wants its own ratio.
    ///
    /// ```
    /// # use morf_input::{Mods, Response, Vec2, FINE_DRAG};
    /// let r = Response {
    ///     drag_delta: Vec2::new(10.0, 0.0),
    ///     mods: Mods { shift: true, ..Mods::default() },
    ///     ..Response::default()
    /// };
    /// assert_eq!(r.drag_fine(FINE_DRAG).x, 1.0);
    /// ```
    #[must_use]
    pub fn drag_fine(&self, fine: f64) -> Vec2 {
        self.drag_delta * if self.mods.shift { fine } else { 1.0 }
    }

    /// Travel since the press with `fine` applied only to the stretches
    /// moved under Shift. An absolute drag (`start + travel`) reads this
    /// rather than scaling [`Response::drag_total`] by the current Shift,
    /// which would rescale the whole gesture and jump when Shift toggles.
    ///
    /// ```
    /// # use morf_input::{Response, Vec2};
    /// let r = Response {
    ///     drag_total: Vec2::new(30.0, 0.0),
    ///     drag_shifted: Vec2::new(10.0, 0.0),
    ///     ..Response::default()
    /// };
    /// assert_eq!(r.drag_travel(0.1).x, 21.0);
    /// ```
    #[must_use]
    pub fn drag_travel(&self, fine: f64) -> Vec2 {
        self.drag_total - self.drag_shifted * (1.0 - fine)
    }

    /// The axis this drag has travelled furthest along since its press, for a
    /// caller that wants to lock to one. `None` until it has moved at all, so
    /// a lock never picks an axis from a single noisy frame.
    ///
    /// ```
    /// # use morf_input::{Axis, Response, Vec2};
    /// let r = Response {
    ///     dragged: true,
    ///     drag_total: Vec2::new(2.0, 40.0),
    ///     ..Response::default()
    /// };
    /// assert_eq!(r.drag_axis(), Some(Axis::Y));
    /// ```
    #[must_use]
    pub fn drag_axis(&self) -> Option<Axis> {
        let d = self.drag_total;
        (self.dragged && (d.x != 0.0 || d.y != 0.0)).then(|| {
            if d.x.abs() >= d.y.abs() {
                Axis::X
            } else {
                Axis::Y
            }
        })
    }

    /// Clicked by one particular button. `clicked` alone says nothing about
    /// which, so a button widget asks for [`Button::Primary`] and a reset
    /// gesture asks for [`Button::Secondary`].
    ///
    /// ```
    /// # use morf_input::{Button, Response};
    /// let r = Response { clicked: true, button: Some(Button::Secondary), ..Response::default() };
    /// assert!(r.clicked_with(Button::Secondary) && !r.clicked_with(Button::Primary));
    /// ```
    #[must_use]
    pub fn clicked_with(&self, b: Button) -> bool {
        self.clicked && self.button == Some(b)
    }

    /// The control's primary action fired: a primary click, or Enter or
    /// Space while focused. What a button means by "pressed".
    ///
    /// ```
    /// # use morf_input::Response;
    /// let r = Response { key_activated: true, ..Response::default() };
    /// assert!(r.activated());
    /// ```
    #[must_use]
    pub fn activated(&self) -> bool {
        self.clicked_with(Button::Primary) || self.key_activated
    }
}

/// Interaction state carried between frames.
///
/// The one rule worth stating: a press *captures* its target. Until release,
/// that target keeps receiving the gesture even if the pointer wanders off it,
/// and nothing else hovers. Without capture a slider stops tracking the instant
/// your hand drifts past its edge, which is the single most common way a
/// hand-rolled UI feels broken.
#[derive(Debug, Clone)]
pub struct Interaction {
    hovered: Option<String>,
    over: Option<String>,
    dropped: Option<(String, String)>,
    active: Option<String>,
    pressed: Option<String>,
    released: Option<String>,
    clicked: Option<String>,
    press_pos: Option<Point>,
    last_pos: Option<Point>,
    drag_delta: Vec2,
    /// Movement since the press made while Shift was held.
    shifted: Vec2,
    dragging: bool,
    /// The buttons that were down last frame, for edge detection.
    was: Buttons,
    /// Buttons held when a capture was cancelled, until their physical release.
    cancelled_buttons: Buttons,
    /// Which button opened the capture, and the modifiers it opened under.
    press_button: Option<Button>,
    press_mods: Mods,
    mods: Mods,
    threshold: f64,
}

impl Default for Interaction {
    fn default() -> Self {
        Self {
            hovered: None,
            over: None,
            dropped: None,
            active: None,
            pressed: None,
            released: None,
            clicked: None,
            press_pos: None,
            last_pos: None,
            drag_delta: Vec2::ZERO,
            shifted: Vec2::ZERO,
            dragging: false,
            was: Buttons::default(),
            cancelled_buttons: Buttons::default(),
            press_button: None,
            press_mods: Mods::default(),
            mods: Mods::default(),
            threshold: DRAG_THRESHOLD,
        }
    }
}

impl Interaction {
    pub fn new() -> Self {
        Self::default()
    }

    /// Rename every target this remembers -- hover, capture, press, the
    /// drop in flight -- through `to`, which answers `None` for a key that
    /// keeps its name. A runtime calls this when a node it tracks by
    /// identity changed name, so a drag survives the reorder it causes.
    pub fn rename(&mut self, to: &dyn Fn(&str) -> Option<String>) {
        let go = |k: &mut Option<String>| {
            if let Some(new) = k.as_deref().and_then(to) {
                *k = Some(new);
            }
        };
        for k in [
            &mut self.hovered,
            &mut self.over,
            &mut self.active,
            &mut self.pressed,
            &mut self.released,
            &mut self.clicked,
        ] {
            go(k);
        }
        if let Some((a, b)) = &mut self.dropped {
            for k in [a, b] {
                if let Some(new) = to(k) {
                    *k = new;
                }
            }
        }
    }

    /// Override [`DRAG_THRESHOLD`] -- a touch screen wants a larger one.
    ///
    /// The threshold must be finite and non-negative. Zero is valid and makes
    /// any non-zero movement a drag; invalid values indicate a programmer
    /// configuration error and panic immediately.
    pub fn with_drag_threshold(mut self, px: f64) -> Self {
        assert!(
            px.is_finite() && px >= 0.0,
            "drag threshold must be finite and non-negative"
        );
        self.threshold = px;
        self
    }

    /// Cancel the current gesture and all one-frame edge state.
    ///
    /// The configured drag threshold is preserved so focus loss can cancel a
    /// capture without changing the interaction policy. A cancelled capture
    /// waits for a physical release; an uncaptured press resets edge history.
    pub fn cancel(&mut self) {
        let threshold = self.threshold;
        let cancelled_buttons = if self.active.is_some() {
            self.was
        } else {
            self.cancelled_buttons
        };
        let was = if cancelled_buttons.is_empty() {
            Buttons::default()
        } else {
            self.was
        };
        *self = Self {
            threshold,
            // Cancelling a capture is not a physical button release. A
            // disappearing target must not turn a still-held button into
            // a new press on the replacement beneath it.
            was,
            cancelled_buttons,
            ..Self::default()
        };
    }

    /// Advance one frame. Call once, before reading any [`Response`].
    pub fn update(&mut self, hit: &Hit, input: PointerInput) {
        self.update_with(hit, input, |_, _, _| None);
    }

    /// Same gesture state machine with an optional non-path containment rule.
    pub fn update_with(
        &mut self,
        hit: &Hit,
        input: PointerInput,
        contains: impl Fn(&str, Option<&str>, Point) -> Option<bool>,
    ) {
        // Edge-triggered flags last exactly one frame.
        self.pressed = None;
        self.released = None;
        self.clicked = None;
        self.dropped = None;
        self.drag_delta = Vec2::ZERO;
        self.cancelled_buttons = Buttons(self.cancelled_buttons.0 & input.buttons.0);

        let over = input
            .pos
            .and_then(|p| hit.at_tagged_with(p, &contains))
            .map(|(key, _)| key.to_owned());
        self.mods = input.mods;
        // A capture belongs to one button: a second one going down mid-drag
        // is ignored, and only the one that pressed can end the gesture.
        let newly = Button::ALL
            .into_iter()
            .find(|&b| input.buttons.contains(b) && !self.was.contains(b));

        if self.active.is_none() {
            if let (Some(b), Some(id)) = (newly, over.clone()) {
                self.press_pos = input.pos;
                self.press_button = Some(b);
                self.press_mods = input.mods;
                self.shifted = Vec2::ZERO;
                self.dragging = false;
                self.pressed = Some(id.clone());
                self.active = Some(id);
            }
        } else if self
            .press_button
            .is_some_and(|b| !input.buttons.contains(b))
        {
            if let Some(id) = self.active.take() {
                if self.dragging {
                    // The pointer may have left every target; a drag that
                    // lands nowhere is a drop back onto its source.
                    let target = over.clone().unwrap_or_else(|| id.clone());
                    self.dropped = Some((id.clone(), target));
                } else if over.as_deref() == Some(id.as_str()) {
                    self.clicked = Some(id.clone());
                }
                self.released = Some(id);
            }
            self.press_pos = None;
            self.dragging = false;
        }

        if self.active.is_some() {
            if let (Some(now), Some(before)) = (input.pos, self.last_pos) {
                self.drag_delta = now - before;
                if input.mods.shift {
                    self.shifted += self.drag_delta;
                }
            }
            if let (Some(now), Some(origin)) = (input.pos, self.press_pos) {
                // Distance from the press, not accumulated travel: a wobble
                // that returns to where it started is still a click.
                if now.distance(origin) > self.threshold {
                    self.dragging = true;
                }
            }
        }

        // A captured target hovers only while the pointer is actually on it;
        // everything else stops hovering for the duration of the gesture.
        self.hovered = match &self.active {
            Some(a) if over.as_deref() == Some(a.as_str()) => over.clone(),
            Some(_) => None,
            None => over.clone(),
        };

        self.over = over;
        self.last_pos = input.pos;
        self.was = input.buttons;
    }

    /// What happened to `id` this frame. Unknown ids report a default
    /// [`Response`], so a target that disappeared mid-gesture is inert rather
    /// than a panic.
    pub fn get(&self, id: &str) -> Response {
        let is = |slot: &Option<String>| slot.as_deref() == Some(id);
        let held = is(&self.active);
        // Everything that names a button is about *this* target's gesture;
        // the edge flags only ever fire on the target that was captured.
        let mine = held || is(&self.pressed) || is(&self.released) || is(&self.clicked);
        Response {
            hovered: is(&self.hovered),
            pressed: is(&self.pressed),
            held,
            released: is(&self.released),
            clicked: is(&self.clicked),
            dragged: held && self.dragging,
            drag_delta: if held && self.dragging {
                self.drag_delta
            } else {
                Vec2::ZERO
            },
            drop_target: self.dragging && !held && is(&self.over),
            dropped_on: self.dropped.as_ref().is_some_and(|(_, t)| t == id),
            button: if mine { self.press_button } else { None },
            mods: self.mods,
            press_mods: if mine {
                self.press_mods
            } else {
                Mods::default()
            },
            drag_total: match (held && self.dragging, self.last_pos, self.press_pos) {
                (true, Some(now), Some(origin)) => now - origin,
                _ => Vec2::ZERO,
            },
            drag_shifted: if held && self.dragging {
                self.shifted
            } else {
                Vec2::ZERO
            },
            double_clicked: false,
            wheel: Vec2::ZERO,
            key_activated: false,
        }
    }

    /// The press that landed this frame, before any capture moved.
    pub fn pressed(&self) -> Option<&str> {
        self.pressed.as_deref()
    }

    /// Source and target of a drag released this frame, for one frame. The
    /// target may be the source, when the drag ended where it began.
    pub fn dropped(&self) -> Option<(&str, &str)> {
        self.dropped.as_ref().map(|(a, b)| (a.as_str(), b.as_str()))
    }

    /// The target under the pointer, capture rules applied.
    pub fn hovered(&self) -> Option<&str> {
        self.hovered.as_deref()
    }

    /// The captured target, if a gesture is in progress.
    pub fn held(&self) -> Option<&str> {
        self.active.as_deref()
    }

    /// The button holding the gesture in flight, if there is one.
    pub fn held_button(&self) -> Option<Button> {
        self.active.as_ref().and(self.press_button)
    }
}

#[cfg(test)]
mod tests;
