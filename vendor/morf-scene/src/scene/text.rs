//! Shaping, line breaking and measuring, cached across resolves.
use rustc_hash::FxHashMap as HashMap;
use std::borrow::Cow;
use std::sync::Arc;

use morf_layout::{Intrinsic, Size};
use morf_text::{Axes, Font, TextRun};

use super::outline::OutlineCache;
use super::{SceneError, SceneSpec, TextGlyph};
use crate::{Content, Element, Theme};

/// A label's lines; most labels wrap to a handful, so they stay inline.
pub(super) type Lines<'t> = smallvec::SmallVec<[Cow<'t, str>; 4]>;

/// One shaped string, kept in [`TextState`] while the font stays the same.
#[derive(Debug, Clone)]
pub(super) struct CachedRun {
    pub(super) caret_map: Option<Arc<morf_text::CaretMap>>,
    pub(super) advance: f64,
    pub(super) ascent: f64,
    pub(super) descent: f64,
    pub(super) line_height: f64,
    /// Its widest word: how narrow a flex row may squeeze it.
    pub(super) min_content: f64,
    pub(super) glyphs: Arc<[TextGlyph]>,
    /// Per-char advances, shaped the first time this string wraps, so every
    /// later width breaks without shaping.
    pub(super) advances: Option<Arc<[(f64, bool)]>>,
    /// Each glyph's source byte offset, when they run in logical order (no
    /// right-to-left text), so a wrapped line's glyphs are a slice of these.
    pub(super) clusters: Option<Arc<[u32]>>,
}

impl CachedRun {
    pub(super) fn from_run(run: TextRun) -> Self {
        let clusters: Arc<[u32]> = run.glyphs.iter().map(|g| g.cluster as u32).collect();
        Self {
            clusters: clusters.is_sorted().then_some(clusters),
            caret_map: None,
            advance: run.advance,
            ascent: run.ascent,
            descent: run.descent,
            line_height: run.line_height,
            min_content: run.min_content,
            glyphs: run
                .glyphs
                .into_iter()
                .map(|g| TextGlyph {
                    id: g.id,
                    x: g.x as f32,
                    y: g.y as f32,
                    font: g.font,
                })
                .collect(),
            advances: None,
        }
    }
}

/// Per-face normalized coordinates, primary face first. What a run is keyed
/// on: two axis settings that round to the same coordinates share a run.
pub(super) type Coords = Arc<[Arc<[i16]>]>;
/// (size bits, primary face id, coordinates).
pub(super) type RunKey = (u64, u64, Coords);
/// A run's key plus the width it broke at and its line cap.
pub(super) type BreakKey = (RunKey, u64, Option<usize>);
/// A paragraph's line byte ranges, whether the cap cut lines off, each
/// line's advance without its trailing spaces, and each line's glyphs sliced
/// from the paragraph's run (empty when they must be shaped line by line).
pub(super) type Breaks = (Vec<std::ops::Range<usize>>, bool, Arc<[f64]>, LineGlyphs);
/// Each line's glyphs, sliced from a paragraph's one run.
pub(super) type LineGlyphs = Arc<[Arc<[TextGlyph]>]>;
/// Per string, per variant: the value and the resolve that last used it.
pub(super) type PerText<K, V> = HashMap<String, HashMap<K, (V, u64)>>;
/// Normalized coordinates per axes, then per (size bits, primary face id).
pub(super) type CoordsCache = HashMap<Axes, HashMap<(u64, Option<u64>), (Coords, u64)>>;

/// Everything shaped, broken and bent across frames: the text half of a
/// [`Resolver`](crate::Resolver). Nothing is flushed wholesale: an
/// entry the last resolve did not use is dropped at its end, so memory tracks
/// the live tree and a steady frame reshapes nothing.
#[derive(Debug, Default)]
pub struct TextState {
    pub(super) layout: morf_layout::LayoutCache,
    pub(super) discover: Discover,
    /// The ids of the spec's faces the cache was filled with.
    pub(super) fonts: Vec<u64>,
    pub(super) generation: u64,
    pub(super) runs: PerText<RunKey, CachedRun>,
    /// Wrapped paragraphs' line breaks, keyed like `runs`.
    pub(super) breaks: PerText<BreakKey, Breaks>,
    /// Axis settings already normalized, so a frame does not re-derive the
    /// same coordinates per measure call. Keyed by axes first so a lookup
    /// borrows them.
    pub(super) coords: CoordsCache,
    /// The coordinates each text key drew with last frame, for `Text::hint`.
    pub(super) last_coords: HashMap<crate::Id, (Coords, u64)>,
    pub(super) outlines: OutlineCache,
    pub(super) borders: crate::border_ramp::BorderCache,
    pub(super) region_cache: crate::regions::RegionCache,
    pub(super) surface_cache: crate::surfaces::Cache,
    /// A finished scene's buffers, emptied for the next resolve to fill.
    pub(super) spare: Spare,
}
pub(super) type Spare = (
    Vec<super::Painted>,
    Vec<super::ResolvedSurface>,
    HashMap<crate::Id, usize>,
);
impl TextState {
    /// Hand a scene you are done with back, so the next resolve fills its
    /// buffers instead of growing new ones.
    pub fn recycle(&mut self, scene: super::ResolvedScene) {
        let super::ResolvedScene {
            mut paint,
            mut surfaces,
            mut at,
            ..
        } = scene;
        paint.clear();
        surfaces.clear();
        at.clear();
        self.spare = (paint, surfaces, at);
    }
    pub fn layout_stats(&self) -> morf_layout::LayoutStats {
        self.layout.stats()
    }
    /// Shaped runs held: one per (string, size, face, axes) variant.
    pub fn len(&self) -> usize {
        self.runs.values().map(HashMap::len).sum()
    }
    /// Start of a resolve: drop every shaped run when the faces they were
    /// shaped with changed.
    pub(super) fn retain_for(&mut self, spec: &SceneSpec) {
        let font_ids = spec.font.iter().chain(&spec.fallback_fonts).map(Font::id);
        if !self.fonts.iter().copied().eq(font_ids.clone()) {
            self.runs.clear();
            self.breaks.clear();
            self.coords.clear();
            self.last_coords.clear();
            self.fonts = font_ids.collect();
            self.layout.clear();
        }
    }
    /// End of a resolve: keep exactly what it used -- and, for the subtrees
    /// it copied rather than walked, what the last `age` resolves used.
    pub(super) fn sweep(&mut self, age: u64) {
        fn keep<K, V>(m: &mut HashMap<K, (V, u64)>, g: u64, age: u64) -> bool {
            m.retain(|_, (_, seen)| g.wrapping_sub(*seen) <= age);
            !m.is_empty()
        }
        let g = self.generation;
        self.runs.retain(|_, m| keep(m, g, age));
        self.breaks.retain(|_, m| keep(m, g, age));
        self.coords.retain(|_, m| keep(m, g, age));
        keep(&mut self.last_coords, g, age);
        self.generation = g.wrapping_add(1);
        self.outlines.sweep(age);
        self.borders.sweep(age);
        self.region_cache.sweep(age);
    }
}

/// Faces for graphemes a chain has no glyph for: given the chain and the
/// text, the faces to append. See `FontDatabase::fallbacks` in morf-text.
pub type FallbackSource = Arc<dyn Fn(&[Font], &str) -> Vec<Font> + Send + Sync>;

/// A [`FallbackSource`] and the faces it found that the scene does not have
/// yet, for the owner to append to its fallback fonts.
#[derive(Default)]
pub(super) struct Discover {
    pub(super) source: Option<FallbackSource>,
    pub(super) found: Vec<Font>,
}
impl std::fmt::Debug for Discover {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Discover")
            .field("source", &self.source.is_some())
            .field("found", &self.found.len())
            .finish()
    }
}
impl Discover {
    // ponytail: a string no installed face covers asks again each time it
    // is shaped (a new size, or after the chain grows). Remember misses if
    // that shows up in a profile.
    fn ask(&mut self, chain: &[Font], text: &str) {
        let Some(source) = &self.source else {
            return;
        };
        for font in source(chain, text) {
            let id = font.id();
            if !chain.iter().chain(&self.found).any(|f| f.id() == id) {
                self.found.push(font);
            }
        }
    }
}

/// What one text node is measured and shaped with.
#[derive(Clone, Copy)]
pub(super) struct Face<'a> {
    pub(super) size: f64,
    pub(super) axes: &'a Axes,
    /// The node's own face, if it set one; tried before the scene's fonts.
    pub(super) font: Option<&'a Font>,
}
impl<'a> Face<'a> {
    pub(super) fn of(e: &'a crate::Element, th: &'a Theme) -> Self {
        Self {
            size: e.text_px(th),
            axes: &e.axes,
            font: e.face_font(th),
        }
    }
}

pub(super) struct Runs<'a> {
    /// The scene's faces, shared into every `Text` that has no face of its own.
    pub(super) fonts: Arc<[Font]>,
    /// The last node face's chain, so a column of icons builds it once.
    pub(super) own_fonts: Option<(u64, Arc<[Font]>)>,
    /// [`SceneSpec::device_scale`]: a line measures the pitch the walk
    /// paints it at, not the face's raw line height.
    pub(super) scale: Option<f64>,
    pub(super) generation: u64,
    pub(super) cache: &'a mut PerText<RunKey, CachedRun>,
    pub(super) breaks: &'a mut PerText<BreakKey, Breaks>,
    pub(super) coords: &'a mut CoordsCache,
    pub(super) last_coords: &'a mut HashMap<crate::Id, (Coords, u64)>,
    pub(super) discover: &'a mut Discover,
}
impl<'a> Runs<'a> {
    /// The faces a node shapes with: its own first, then the scene's.
    pub(super) fn fonts_for(&mut self, face: Face<'_>) -> Arc<[Font]> {
        let Some(own) = face.font else {
            return self.fonts.clone();
        };
        if let Some((id, fonts)) = &self.own_fonts
            && *id == own.id()
        {
            return fonts.clone();
        }
        let fonts: Arc<[Font]> = std::iter::once(own).chain(&*self.fonts).cloned().collect();
        self.own_fonts = Some((own.id(), fonts.clone()));
        fonts
    }
    /// Per-face coordinates for `face`, memoised per (size, font, axes).
    pub(super) fn coords(&mut self, fonts: &[Font], face: Face<'_>) -> Coords {
        let key = (face.size.to_bits(), fonts.first().map(Font::id));
        let generation = self.generation;
        if let Some((c, seen)) = self.coords.get_mut(face.axes).and_then(|m| m.get_mut(&key)) {
            *seen = generation;
            return c.clone();
        }
        let settings = face.axes.to_vec();
        let coords: Coords = fonts
            .iter()
            .map(|f| {
                morf_text::normalized_coords(f, face.size, &settings)
                    .map_or_else(|_| Arc::from(&[][..]), Arc::from)
            })
            .collect::<Vec<_>>()
            .into();
        self.coords
            .entry(face.axes.clone())
            .or_default()
            .insert(key, (coords.clone(), generation));
        coords
    }
    /// Whether `key` drew at these coordinates last frame too. False only
    /// for the frame after an axis moved, which is what turns hinting off
    /// mid-tween; text seen for the first time counts as settled.
    pub(super) fn settled(&mut self, key: &crate::Id, coords: &Coords) -> bool {
        match self
            .last_coords
            .insert(key.clone(), (coords.clone(), self.generation))
        {
            Some((last, _)) => last == *coords,
            None => true,
        }
    }
    pub(super) fn run(
        &mut self,
        text: &str,
        face: Face<'_>,
    ) -> Result<Option<&CachedRun>, morf_text::Error> {
        let fonts = self.fonts_for(face);
        let Some(font) = fonts.first() else {
            return Ok(None);
        };
        let coords = self.coords(&fonts, face);
        // Nested so a hit borrows `text` instead of allocating a key for it:
        // `run` is called several times per line, per frame.
        let key: RunKey = (face.size.to_bits(), font.id(), coords);
        let generation = self.generation;
        if self.cache.get(text).is_none_or(|m| !m.contains_key(&key)) {
            let settings = face.axes.to_vec();
            let run = morf_text::shape_run(&fonts, text, face.size, &settings)?;
            // Glyph 0 is .notdef: the chain has nothing for some grapheme.
            if run.glyphs.iter().any(|g| g.id == 0) {
                self.discover.ask(&fonts, text);
            }
            let run = CachedRun::from_run(run);
            self.cache
                .entry(text.to_owned())
                .or_default()
                .insert(key.clone(), (run, generation));
        }
        Ok(self
            .cache
            .get_mut(text)
            .and_then(|m| m.get_mut(&key))
            .map(|(run, seen)| {
                *seen = generation;
                &*run
            }))
    }
    /// The lines `text` breaks into at `max` width, capped at `cap` of them
    /// with an ellipsis on the last. One line when it fits, or when there is
    /// no font to break against.
    ///
    /// Every line is a slice of `text`, so the overwhelmingly common case --
    /// a label that fits -- allocates the `Vec` and nothing else. Only an
    /// ellipsised last line owns its bytes. The breaks are cached like runs:
    /// a steady paragraph is broken once, not once per frame.
    pub(super) fn caret_map(
        &mut self,
        text: &str,
        face: Face<'_>,
    ) -> Result<Arc<morf_text::CaretMap>, SceneError> {
        self.run(text, face)?;
        let fonts = self.fonts_for(face);
        let coords = self.coords(&fonts, face);
        let key = fonts.first().map(|f| (face.size.to_bits(), f.id(), coords));
        if let Some(map) = key
            .as_ref()
            .and_then(|key| self.cache.get(text)?.get(key)?.0.caret_map.clone())
        {
            return Ok(map);
        }
        let map = Arc::new(if fonts.is_empty() {
            morf_text::CaretMap::fallback(text, face.size * 0.6)
        } else {
            morf_text::CaretMap::new(&fonts, text, face.size, &face.axes.to_vec())?
        });
        if let Some(run) = key.and_then(|key| self.cache.get_mut(text)?.get_mut(&key)) {
            run.0.caret_map = Some(map.clone());
        }
        Ok(map)
    }

    pub(super) fn line_ranges(
        &mut self,
        text: &str,
        face: Face<'_>,
        width: f64,
    ) -> Vec<std::ops::Range<usize>> {
        let _ = self.lines(text, face, width, None);
        let fonts = self.fonts_for(face);
        if let Some(font) = fonts.first() {
            let key = (
                (face.size.to_bits(), font.id(), self.coords(&fonts, face)),
                width.to_bits(),
                None,
            );
            if let Some(((ranges, ..), _)) = self.breaks.get(text).and_then(|m| m.get(&key)) {
                return ranges.clone();
            }
        }
        let mut at = 0;
        text.split('\n')
            .map(|s| {
                let range = at..at + s.len();
                at = range.end + 1;
                range
            })
            .collect()
    }

    pub(super) fn lines<'t>(
        &mut self,
        text: &'t str,
        face: Face<'_>,
        max: f64,
        cap: Option<usize>,
    ) -> Lines<'t> {
        let one = || smallvec::smallvec![Cow::Borrowed(text)];
        if max.is_nan()
            || max <= 0.0
            || (self.measure(text, face).width <= max + 0.5 && !text.contains('\n'))
        {
            return one();
        }
        let fonts = self.fonts_for(face);
        let Some(font) = fonts.first() else {
            return one();
        };
        let key: BreakKey = (
            (face.size.to_bits(), font.id(), self.coords(&fonts, face)),
            max.to_bits(),
            cap,
        );
        let generation = self.generation;
        if self.breaks.get(text).is_none_or(|m| !m.contains_key(&key)) {
            // `measure` above cached the run this string wraps from.
            let Some((run, _)) = self.cache.get_mut(text).and_then(|m| m.get_mut(&key.0)) else {
                return one();
            };
            if run.advances.is_none() {
                let settings = face.axes.to_vec();
                let Ok(a) = morf_text::char_advances(&fonts, text, face.size, &settings) else {
                    return one();
                };
                run.advances = Some(a.into());
            }
            let advances = run.advances.as_deref().unwrap_or_default();
            let lines = morf_text::break_lines_from_advances(text, advances, max);
            let n = cap.unwrap_or(usize::MAX).max(1);
            let ranges: Vec<_> = lines.iter().take(n).map(|l| l.text_range.clone()).collect();
            let cut = lines.len() > n;
            let widths: Arc<[f64]> = lines.iter().take(n).map(|l| l.advance).collect();
            // An ellipsised last line has bytes the paragraph never shaped.
            let whole = ranges.len() - usize::from(cut);
            let sliced = run
                .clusters
                .as_deref()
                .map_or_else(Arc::default, |clusters| {
                    ranges[..whole]
                        .iter()
                        .map(|r| {
                            slice(
                                &run.glyphs,
                                clusters,
                                r.start,
                                r.start + text[r.clone()].trim_end().len(),
                            )
                        })
                        .collect()
                });
            self.breaks
                .entry(text.to_owned())
                .or_default()
                .insert(key.clone(), ((ranges, cut, widths, sliced), generation));
        }
        let Some(((ranges, cut, ..), seen)) =
            self.breaks.get_mut(text).and_then(|m| m.get_mut(&key))
        else {
            return one();
        };
        *seen = generation;
        let mut out: Lines<'t> = ranges
            .iter()
            .map(|r| Cow::Borrowed(text[r.clone()].trim_end()))
            .collect();
        if *cut {
            // ponytail: the ellipsis is appended, not measured -- a capped
            // line can overhang by one glyph. Re-break the last line against
            // `max - advance('…')` if that shows.
            if let Some(last) = out.last_mut() {
                last.to_mut().push('\u{2026}');
            }
        }
        if out.is_empty() {
            out.push(Cow::Borrowed(""));
        }
        out
    }
    /// The glyphs of each line [`Self::lines`] broke `text` into at `max`,
    /// sliced from its one shaped run, so a new width re-breaks without
    /// shaping a line, and each line's advance. Empty when the lines must be
    /// shaped one by one.
    pub(super) fn line_glyphs(
        &mut self,
        text: &str,
        face: Face<'_>,
        max: f64,
        cap: Option<usize>,
    ) -> (Arc<[f64]>, LineGlyphs) {
        let fonts = self.fonts_for(face);
        let Some(font) = fonts.first() else {
            return Default::default();
        };
        let key: BreakKey = (
            (face.size.to_bits(), font.id(), self.coords(&fonts, face)),
            max.to_bits(),
            cap,
        );
        self.breaks
            .get(text)
            .and_then(|m| m.get(&key))
            .map_or_else(Default::default, |((.., widths, sliced), _)| {
                (widths.clone(), sliced.clone())
            })
    }
    /// A wrapped label's height. Every line has the one pitch its face sets,
    /// whatever its text, so no line is shaped to find it.
    pub(super) fn wrapped(
        &mut self,
        text: &str,
        face: Face<'_>,
        max: f64,
        cap: Option<usize>,
    ) -> f64 {
        let lines = self.lines(text, face, max, cap).len();
        lines as f64 * self.measure(text, face).height
    }
    pub(super) fn measure(&mut self, text: &str, face: Face<'_>) -> Size {
        self.measured(text, face).0
    }
    /// [`Self::measure`] and the widest word, from one lookup.
    pub(super) fn measured(&mut self, text: &str, face: Face<'_>) -> (Size, f64) {
        let (size, scale) = (face.size, self.scale);
        match self.run(text, face) {
            // ponytail: no font → a monospace guess, so layout tests stay
            // font-free. Wrong widths are visible the moment a font is set.
            Ok(None) | Err(_) => {
                let em = |n: usize| n as f64 * size * 0.6;
                let word = text.split_ascii_whitespace().map(|w| w.chars().count());
                (
                    Size::new(em(text.chars().count()), size * 1.25),
                    em(word.max().unwrap_or(0)),
                )
            }
            // The snapped pitch the walk stacks lines at, as egui rounds each
            // row to a device pixel: a raw 15.6 pt Barlow line at 1.5x would
            // otherwise measure 0.27 pt taller than it paints, per line.
            Ok(Some(r)) => (
                Size::new(r.advance, super::snap(r.line_height, scale)),
                r.min_content,
            ),
        }
    }
}

/// The glyphs of bytes `start..end`, moved so the first sits at the pen's
/// origin. `clusters` are in logical order, one per glyph.
// ponytail: kerning and ligatures across a break keep the paragraph's
// shaping; at a space (where lines break) there is none to lose.
fn slice(glyphs: &[TextGlyph], clusters: &[u32], start: usize, end: usize) -> Arc<[TextGlyph]> {
    let at = |b: usize| clusters.partition_point(|&c| (c as usize) < b);
    let line = &glyphs[at(start)..at(end)];
    let x0 = line.first().map_or(0.0, |g| g.x);
    line.iter()
        .map(|g| TextGlyph { x: g.x - x0, ..*g })
        .collect()
}

/// Exactly the fields [`fit`] consumes, as bytes the layout cache compares
/// in full. Strings carry their length, so no two payloads share an
/// encoding, and nothing is formatted.
pub(super) fn layout_key(e: &Element, th: &Theme, scale: Option<f64>, out: &mut Vec<u8>) {
    let Content::Text(t) = &e.content else {
        return;
    };
    // Laid out as its stand-in: what it says is paint, not layout.
    out.push(u8::from(e.extras().measure_as.is_some()));
    let measured = e.extras().measure_as.as_deref().unwrap_or(t);
    let mut bytes = |b: &[u8]| {
        out.extend_from_slice(&b.len().to_le_bytes());
        out.extend_from_slice(b);
    };
    bytes(measured.as_bytes());
    match &e.extras().reserve {
        Some(r) => bytes(r.as_bytes()),
        None => out.extend_from_slice(&u64::MAX.to_le_bytes()),
    }
    let samples = e.extras().reserve_all.as_deref().unwrap_or(&[]);
    out.extend_from_slice(&samples.len().to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.len().to_le_bytes());
        out.extend_from_slice(sample.as_bytes());
    }
    // Four-byte tags, so the count is all the framing they need.
    out.extend_from_slice(&e.axes.iter().count().to_le_bytes());
    for (tag, value) in e.axes.iter() {
        out.extend_from_slice(tag.as_bytes());
        out.extend_from_slice(&value.to_bits().to_le_bytes());
    }
    out.extend_from_slice(&e.text_px(th).to_bits().to_le_bytes());
    // 0 is "no face of its own"; ids shift up one past it.
    out.extend_from_slice(&e.face_font(th).map_or(0, |f| f.id() + 1).to_le_bytes());
    // usize::MAX is "no cap".
    out.extend_from_slice(&e.lines.unwrap_or(usize::MAX).to_le_bytes());
    out.push(u8::from(e.extras().editable_text.is_some()));
    // Line heights snap to the device scale, so a scale change remeasures.
    out.extend_from_slice(&scale.map_or(u64::MAX, f64::to_bits).to_le_bytes());
}

/// A content leaf's size: a paragraph wrapped to its room when it needs it.
/// Its widest word is as far as a flex row may squeeze it, unless a line cap
/// asked for an ellipsis instead.
pub(super) fn fit(runs: &mut Runs, th: &Theme, e: &crate::Element, room: Option<f64>) -> Intrinsic {
    let Content::Text(t) = &e.content else {
        // Painted content takes its box from the node: no room changes it.
        return Intrinsic {
            fluid: false,
            ..Size::ZERO.into()
        };
    };
    let face = Face::of(e, th);
    // A stand-in is a one-line box, squeezable like a reservation: its size
    // and floor never depend on what the text says, so neither does layout.
    if let Some(stand_in) = &e.extras().measure_as {
        let (one_line, _) = runs.measured(stand_in, face);
        let width = room.map_or(one_line.width, |room| one_line.width.min(room.max(0.0)));
        return Intrinsic {
            size: Size::new(width, one_line.height),
            min_width: 0.0,
            fluid: true,
        };
    }
    let (one_line, word) = runs.measured(t, face);
    if e.extras().editable_text.is_some() {
        return Intrinsic {
            size: Size::new(room.unwrap_or(one_line.width + 2.), one_line.height),
            min_width: 0.0,
            fluid: true,
        };
    }
    let min_width = if e.lines.is_some() { 0.0 } else { word };
    // A room narrower than a word is overflowed, not broken mid-word.
    let room = room.map(|r| r.max(min_width));
    // Hard breaks alone: its widest line by its lines, like one line.
    let broken = t.contains('\n').then(|| {
        let lines = runs.lines(t, face, f64::INFINITY, e.lines);
        let width = lines
            .iter()
            .map(|line| runs.measure(line, face).width)
            .fold(0., f64::max);
        Size::new(width, lines.len() as f64 * one_line.height)
    });
    let widest = broken.map_or(one_line.width, |b| b.width);
    let mut fit = match room {
        // The room it wrapped into, not its longest line: a paragraph that
        // reported the ragged width would then be centred inside its own
        // column, aligned with nothing above it. Text that only breaks
        // where it says hugs its widest line: a two-line tooltip is not as
        // wide as the window it floats in.
        Some(room) if room > 0.0 && widest > room + 0.5 => {
            Size::new(room, runs.wrapped(t, face, room, e.lines))
        }
        _ => broken.unwrap_or(one_line),
    };
    // The reserved string widens the box and nothing else: its own height is
    // the same line at the same size, and a longer value still measures long.
    if let Some(r) = &e.extras().reserve {
        fit.width = fit.width.max(runs.measure(r, face).width);
    }
    if let Some(samples) = &e.extras().reserve_all {
        for sample in &**samples {
            fit.width = fit.width.max(runs.measure(sample, face).width);
        }
    }
    Intrinsic {
        size: fit,
        min_width,
        // The room never drops below `min_width`, so a line no wider than
        // that never wraps: one word, or a value that fits its reservation.
        fluid: t.contains('\n') || one_line.width > min_width + 0.5,
    }
}
#[cfg(test)]
mod tests {
    use super::super::*;
    use crate::prelude::*;

    #[test]
    fn caches_keep_only_what_the_last_resolve_used() {
        let tree = |n: usize, tag: &str| {
            col((0..n).map(|i| {
                row([
                    // Each its own height: equal welds share one entry.
                    block(12., 12. + i as f64 / 4.),
                    text(format!("{tag}{i}")).id(format!("{tag}{i}")),
                ])
                .weld()
                .fill(Role::Surface)
            }))
        };
        let spec = |n, tag| {
            SceneSpec::new(tree(n, tag))
                .offered(Size::new(200., 8192.))
                .font(Font::new(epaint_default_fonts::HACK_REGULAR).unwrap())
        };
        let mut text = TextState::default();
        text.resolve(&spec(300, "a")).unwrap();
        assert_eq!(
            text.outlines.entries.len(),
            300,
            "no cap flushes a big tree"
        );
        text.resolve(&spec(1, "b")).unwrap();
        assert_eq!(text.outlines.entries.len(), 1);
        assert_eq!(text.len(), 1, "only b0's run is left");
        assert_eq!(text.last_coords.len(), 1, "only b0's hinting state is left");
    }

    #[test]
    fn explicit_newlines_keep_line_caps_and_intrinsic_height_even_when_width_fits() {
        let mut cache = TextState::default();
        let font = font();
        let one = cache
            .resolve(&SceneSpec::new(text("override").id("one")).font(font.clone()))
            .unwrap();
        let single = one.layout.frame("one").unwrap().size;
        for width in [None, Some(600.)] {
            for cap in [None, Some(3), Some(2)] {
                let mut label = text("override\nnext\nend").id("multiline");
                if let Some(cap) = cap {
                    label = label.lines(cap);
                }
                let mut root = col([label]);
                if let Some(width) = width {
                    root = root.w(width);
                }
                let scene = cache
                    .resolve(&SceneSpec::new(root).font(font.clone()))
                    .unwrap();
                let count = scene
                    .paint
                    .iter()
                    .filter(|paint| &*paint.key == "multiline" && paint.layer == Layer::Text)
                    .count();
                let expected = cap.unwrap_or(3);
                assert_eq!(
                    count, expected,
                    "explicit lines survive a wide offer and respect cap {cap:?}"
                );
                let size = scene.layout.frame("multiline").unwrap().size;
                assert!(
                    (size.height - single.height * expected as f64).abs() < 1e-9,
                    "{count} painted lines need matching intrinsic height: {size:?}"
                );
                if width.is_none() {
                    assert!(
                        (size.width - single.width).abs() < 1e-9,
                        "intrinsic width is the longest line, not all lines concatenated"
                    );
                }
            }
        }
    }

    #[test]
    fn a_fallback_source_fills_in_a_missing_glyph_once() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let asked = Arc::new(AtomicUsize::new(0));
        let mut r = crate::Resolver::new();
        let count = asked.clone();
        r.set_fallback_source(Some(Arc::new(move |_, text: &str| {
            count.fetch_add(1, SeqCst);
            let emoji = Font::new(epaint_default_fonts::NOTO_EMOJI_REGULAR).unwrap();
            if text.contains('\u{1F600}') {
                vec![emoji]
            } else {
                vec![]
            }
        })));
        let mut spec = SceneSpec::new(col![text("A\u{1F600}").id("t"), text("plain")]).font(font());
        r.resolve(&spec).unwrap();
        let found = r.take_found_fallbacks();
        assert_eq!(found.len(), 1, "only the string with a .notdef asks");
        assert_eq!(asked.load(SeqCst), 1);
        spec.fallback_fonts = found;
        let scene = r.resolve(&spec).unwrap();
        let glyphs = scene
            .paint
            .iter()
            .filter_map(|p| p.text.as_ref())
            .flat_map(|t| t.glyphs.iter());
        assert!(
            glyphs.clone().any(|g| g.font == 1),
            "the found face drew the emoji"
        );
        assert!(glyphs.clone().all(|g| g.id != 0), "nothing left as .notdef");
        r.resolve(&spec).unwrap();
        assert_eq!(asked.load(SeqCst), 1, "a covered chain never asks again");
        assert!(r.take_found_fallbacks().is_empty());
    }

    #[test]
    fn a_resized_paragraph_rebreaks_without_shaping_a_line() {
        let para = "one two three four five six seven eight nine ten";
        let mut state = TextState::default();
        for w in [80., 95., 110., 130., 160.] {
            let spec = SceneSpec::new(col![text(para).id("p")].w(w)).font(font());
            let scene = state.resolve(&spec).unwrap();
            assert_eq!(state.len(), 1, "a width of {w} shaped a line on its own");
            let painted: Vec<Vec<(u32, f32)>> = scene
                .paint
                .iter()
                .filter_map(|p| p.text.as_ref())
                .map(|t| t.glyphs.iter().map(|g| (g.id, g.x)).collect())
                .collect();
            assert!(painted.len() > 1, "{w} did not wrap");
            let ranges = &state.breaks[para].values().next().unwrap().0.0;
            for (line, r) in painted.iter().zip(ranges) {
                let own = morf_text::shape_run(&[font()], para[r.clone()].trim_end(), 14.0, &[]);
                let own: Vec<(u32, f32)> = own
                    .unwrap()
                    .glyphs
                    .iter()
                    .map(|g| (g.id, g.x as f32))
                    .collect();
                assert_eq!(line, &own, "{w}: {:?}", &para[r.clone()]);
            }
            state.recycle(scene);
        }
    }

    #[test]
    fn a_steady_paragraph_reuses_its_line_breaks() {
        let para = "one two three four five six seven eight nine ten";
        let spec = SceneSpec::new(col![text(para).id("p")].w(80.))
            .font(Font::new(epaint_default_fonts::HACK_REGULAR).unwrap());
        let mut text = TextState::default();
        let lines = |s: &ResolvedScene| s.paint.iter().filter(|p| p.layer == Layer::Text).count();
        assert!(lines(&text.resolve(&spec).unwrap()) > 1);
        // Doctor the cached breaks: a resolve that re-broke would not see it.
        for ((ranges, ..), _) in text.breaks.values_mut().flat_map(|m| m.values_mut()) {
            *ranges = std::iter::once(0..para.len()).collect();
        }
        assert_eq!(lines(&text.resolve(&spec).unwrap()), 1);
    }

    #[test]
    fn a_stretched_label_is_centred_in_the_room_its_row_gave_it() {
        let hack = Font::new(epaint_default_fonts::HACK_REGULAR).unwrap();
        let root = row![
            text("ab").grow(1.).text_align(TextAlign::Center).id("t"),
            block(20., 10.)
        ]
        .w(200.);
        let s = resolve(&SceneSpec::new(root).font(hack.clone())).unwrap();
        let f = s.layout.frame("t").unwrap();
        assert!(f.size.width > 150., "the row stretched it: {f:?}");
        let advance = morf_text::shape_run(&[hack], "ab", 14.0, &[])
            .unwrap()
            .advance;
        let x = s
            .paint
            .iter()
            .find_map(|p| p.text.as_ref())
            .unwrap()
            .origin
            .x;
        assert!((x - (f.x + (f.size.width - advance) / 2.)).abs() < 1e-9);
    }

    #[test]
    fn each_wrapped_line_is_aligned_on_its_own() {
        let hack = Font::new(epaint_default_fonts::HACK_REGULAR).unwrap();
        let em = morf_text::shape_run(std::slice::from_ref(&hack), "a", 14.0, &[])
            .unwrap()
            .advance;
        let para = "one two three four five six seven eight nine ten";
        let paint = |align| {
            let root = col![text(para).text_align(align).id("p")].w(120.);
            let s = resolve(&SceneSpec::new(root).font(hack.clone())).unwrap();
            let f = s.layout.frame("p").unwrap();
            let lines: Vec<(f64, f64)> = s
                .paint
                .iter()
                .filter_map(|p| p.text.as_ref())
                .map(|t| {
                    // Monospaced: a line ends one advance past its last glyph.
                    let last = t.glyphs.last().map_or(0., |g| f64::from(g.x) + em);
                    (t.origin.x - f.x, t.origin.x + last - f.right())
                })
                .collect();
            assert!(lines.len() > 2, "{align:?} wrapped");
            lines
        };
        assert!(paint(TextAlign::Start).iter().all(|&(l, _)| l.abs() < 1e-9));
        let end = paint(TextAlign::End);
        assert!(end.iter().all(|&(_, r)| r.abs() < 1e-3), "{end:?}");
        assert!(
            end.iter().any(|&(l, _)| l > em / 2.),
            "a short line moved right: {end:?}"
        );
        let centre = paint(TextAlign::Center);
        assert!(
            centre.iter().all(|&(l, r)| (l + r).abs() < 1e-3),
            "{centre:?}"
        );
    }

    #[test]
    fn a_wrapped_paragraph_fills_its_column_instead_of_its_longest_line() {
        let long = "wrap ".repeat(40);
        let root = row([
            col([text("About").text_size(18.).id("h"), text(long).id("p")])
                .gap(6.)
                .flex(1.)
                .id("col"),
            block(90., 40.).shrink(0.),
        ])
        .gap(10.);
        let mut sp = SceneSpec::new(root).offered(Size::new(320., 200.));
        sp.font = Some(font());
        let s = resolve(&sp).unwrap();
        let (col, p) = (s.layout.frame("col").unwrap(), s.layout.frame("p").unwrap());
        assert_eq!(
            (p.x, p.size.width),
            (col.x, col.size.width),
            "{p:?} {col:?}"
        );
    }

    #[test]
    fn the_same_paragraph_wraps_to_each_width_it_is_given_and_a_row_share_too() {
        let long = "wrap ".repeat(40);
        // Two copies of one string in two widths: each wraps to its own,
        // so the wider one is shorter. A third beside a sibling in a
        // definite row gets its flex share, narrower than the row.
        let root = col([
            col([text(long.clone()).id("a")]).w(120),
            col([text(long.clone()).id("b")]).w(240),
            row([
                text(long.clone()).id("c").shrink(1.0),
                text(long).id("d").shrink(1.0),
            ])
            .w(300),
        ]);
        let mut sp = SceneSpec::new(root);
        sp.font = Some(font());
        let s = resolve(&sp).unwrap();
        let f = |k| s.layout.frame(k).unwrap().size;
        assert!(
            f("a").width <= 120.1 && f("b").width <= 240.1,
            "{:?} {:?}",
            f("a"),
            f("b")
        );
        assert!(
            f("a").height > f("b").height * 1.5,
            "{:?} {:?}",
            f("a"),
            f("b")
        );
        assert!(
            f("c").width <= 150.1 && f("c").height > f("b").height,
            "{:?}",
            f("c")
        );
        let lines = |k| {
            s.paint
                .iter()
                .filter(|p| &*p.key == k && p.layer == Layer::Text)
                .count()
        };
        assert!(
            lines("a") > lines("b") && lines("c") > lines("b"),
            "{} {} {}",
            lines("a"),
            lines("b"),
            lines("c")
        );
    }

    #[test]
    fn a_row_squeezed_below_its_words_keeps_them_whole() {
        let word = |t: &str| {
            let mut sp = SceneSpec::new(col([text(t).id("w")]));
            sp.font = Some(font());
            resolve(&sp).unwrap().layout.frame("w").unwrap().size.width
        };
        // Far narrower than "Record" and "Region" side by side: each label
        // wraps between its words, not inside one, and the row overflows.
        let mut sp =
            SceneSpec::new(row([text("Record Button").id("a"), text("Loop Region").id("b")]).w(40));
        sp.font = Some(font());
        let s = resolve(&sp).unwrap();
        let f = |k| s.layout.frame(k).unwrap();
        let lines = |k| {
            s.paint
                .iter()
                .filter(|p| &*p.key == k && p.layer == Layer::Text)
                .count()
        };
        assert_eq!((lines("a"), lines("b")), (2, 2));
        assert!(f("a").size.width >= word("Button") - 1e-9, "{:?}", f("a"));
        assert!(f("b").size.width >= word("Region") - 1e-9, "{:?}", f("b"));
        assert!(f("b").x >= f("a").right() - 1e-9);
    }

    /// RELAY's about panel, in its 440x156 window: a column of small
    /// wrapped notes beside the meters, more than the window holds. A
    /// column squeezed that far overflows; it never squeezes a note below
    /// the lines it paints, or the note paints over the one under it.
    #[test]
    fn a_squeezed_column_of_wrapped_notes_overflows_rather_than_overlapping() {
        const NOTES: [&str; 9] = [
            "Rewritten from scratch: one small core, one plugin, one worker.",
            "Internet rooms over WebRTC with Opus up to 510 kbps, adapting to the slowest listener under a ceiling you pick; lossless on a LAN.",
            "Anyone can listen in a browser at relay.matari-audio.com/<room>, with their own volume.",
            "Browser listeners can talk back with their mic; the plugin plays it and shows who is talking.",
            "Nothing is sent over the internet during silence.",
            "The buffer sizes itself to the network and resyncs in silence.",
            "IN and OUT meters, each with its own fader.",
            "The editor keeps its scale when reopened.",
            "Windows, macOS (signed and notarized, Universal) and Linux.",
        ];
        let notes: Vec<El> = NOTES
            .iter()
            .enumerate()
            .map(|(i, n)| text(format!("·  {n}")).text_size(10.).id(format!("n{i}")))
            .collect();
        let about = col([
            row([
                text("Version 0.2.0").text_size(11.),
                block(0., 0.).grow(1.),
                text("Matari Audio · MPL-2.0").text_size(10.),
            ])
            .w(Len::Pct(100.)),
            col(notes).gap(2.).align(Align::Start),
            block(0., 0.).grow(1.),
            text("Full changelog").text_size(10.),
        ])
        .gap(6.)
        .align(Align::Start)
        .pad(8.)
        .grow(1.);
        let left = col([block(0., 18.), about]).gap(6.).grow(1.);
        let root = row([left, block(110., 100.).shrink(0.)]).gap(12.).pad(10.);
        let mut sp = SceneSpec::new(root).offered(Size::new(440., 156.));
        sp.font = Some(font());
        let mut state = TextState::default();
        for _ in 0..2 {
            let s = state.resolve(&sp).unwrap();
            let mut below = 0.0;
            for i in 0..NOTES.len() {
                let k = format!("n{i}");
                let f = s.layout.frame(k.as_str()).unwrap();
                let lines = s
                    .paint
                    .iter()
                    .filter(|p| *p.key == *k && p.layer == Layer::Text)
                    .count();
                assert!(f.size.width <= 282.1, "{k} fits its column: {f:?}");
                assert!(
                    f.size.height >= lines as f64 * 10.,
                    "{k}: {lines} lines in {f:?}"
                );
                assert!(f.y >= below - 1e-9, "{k} overlaps the note above: {f:?}");
                below = f.y + f.size.height;
            }
        }
    }

    #[test]
    fn a_narrow_column_wraps_a_paragraph_and_grows_taller() {
        let long = "wrap ".repeat(40);
        let one = {
            let mut sp = SceneSpec::new(col([text(long.clone()).id("t")]));
            sp.font = Some(font());
            resolve(&sp).unwrap().layout.frame("t").unwrap().size
        };
        let mut sp = SceneSpec::new(col([text(long.clone()).id("t")]).w(120));
        sp.font = Some(font());
        let s = resolve(&sp).unwrap();
        let lines = s
            .paint
            .iter()
            .filter(|p| &*p.key == "t" && p.layer == Layer::Text)
            .count();
        assert!(lines > 3, "wrapped into {lines} lines");
        let f = s.layout.frame("t").unwrap().size;
        assert!(f.width <= 120.1 && f.height > one.height * 3., "{f:?}");
        let mut capped = sp.clone();
        capped.root = col([text(long).id("t").lines(2)]).w(120);
        let c = resolve(&capped).unwrap();
        assert_eq!(
            c.paint
                .iter()
                .filter(|p| &*p.key == "t" && p.layer == Layer::Text)
                .count(),
            2,
            "capped at two lines"
        );
    }

    #[test]
    fn text_cache_keys_on_size_as_well_as_string() {
        let mut cache = TextState::default();
        let mut sp = SceneSpec::new(row([
            text("hi").text_size(12.).id("a"),
            text("hi").text_size(24.).id("b"),
        ]));
        sp.font = Some(font());
        cache.resolve(&sp).unwrap();
        assert_eq!(cache.len(), 2, "one string, two sizes");
    }

    #[test]
    fn weight_reaches_the_run_and_keys_the_cache() {
        let mut cache = TextState::default();
        let mut sp = SceneSpec::new(row![
            text("hi").id("a"),
            text("hi").text_weight(Weight::BOLD).id("b")
        ]);
        sp.font = Some(Font::new(ttf_inter::REGULAR).unwrap());
        cache.resolve(&sp).unwrap();
        // Same string, two weights of a variable face: two shaped runs, not
        // one reused at the wrong instance.
        assert_eq!(cache.len(), 2);
        // A static face shapes the same at any weight, so it shares one.
        let mut hack = TextState::default();
        sp.font = Some(Font::new(epaint_default_fonts::HACK_REGULAR).unwrap());
        hack.resolve(&sp).unwrap();
        assert_eq!(hack.len(), 1);
        sp.font = Some(Font::new(ttf_inter::REGULAR).unwrap());
        let s = cache.resolve(&sp).unwrap();
        let w: Vec<Option<f32>> = s
            .paint
            .iter()
            .filter(|p| p.layer == Layer::Text)
            .filter_map(|p| p.text.as_ref().map(|t| t.axes.get("wght")))
            .collect();
        assert_eq!(w, [None, Some(700.)]);
    }

    #[test]
    fn hinting_pauses_for_the_frame_after_an_axis_moves() {
        let inter = Font::new(ttf_inter::REGULAR).unwrap();
        let hint_at = |w: f32, cache: &mut TextState| {
            let mut sp = SceneSpec::new(row([text("hi").text_axis("wght", w).id("t")]));
            sp.font = Some(inter.clone());
            let s = cache.resolve(&sp).unwrap();
            s.paint.iter().find_map(|p| p.text.as_ref()).unwrap().hint
        };
        let mut cache = TextState::default();
        assert!(hint_at(400., &mut cache), "first frame is settled");
        assert!(hint_at(400., &mut cache));
        assert!(!hint_at(500., &mut cache), "the frame it moved on");
        assert!(hint_at(500., &mut cache), "settled again");
        // Two settings that round to the same coordinates are one instance.
        assert!(hint_at(500.001, &mut cache));
    }

    #[test]
    fn icon_runs_are_never_hinted() {
        let inter = Font::new(ttf_inter::REGULAR).unwrap();
        let hint_of = |s: &str| {
            let mut sp = SceneSpec::new(row([text(s).id("t")]));
            sp.font = Some(inter.clone());
            let s = TextState::default().resolve(&sp).unwrap();
            s.paint.iter().find_map(|p| p.text.as_ref()).unwrap().hint
        };
        assert!(hint_of("hi"));
        assert!(!hint_of("\u{e3b4}"), "a Private Use Area glyph is an icon");
    }

    #[test]
    fn text_cache_survives_frames_and_carries_glyphs() {
        let mut cache = TextState::default();
        let mut sp = SceneSpec::new(row([text("hi").id("t")]));
        sp.font = Some(Font::new(epaint_default_fonts::HACK_REGULAR).unwrap());
        let s = cache.resolve(&sp).unwrap();
        assert_eq!(cache.len(), 1);
        let t = s
            .paint
            .iter()
            .find(|p| p.layer == Layer::Text)
            .unwrap()
            .text
            .as_ref()
            .unwrap();
        assert_eq!(t.glyphs.len(), 2);
        assert!(t.glyphs[1].x > 0.);
        let next = cache.resolve(&sp).unwrap();
        let next_text = next.paint.iter().find_map(|p| p.text.as_ref()).unwrap();
        assert!(Arc::ptr_eq(&t.glyphs, &next_text.glyphs));
        assert_eq!(cache.len(), 1);
        assert!(
            s.paint == next.paint,
            "unchanged text must retain its paint"
        );
        let mut changed_face = next_text.clone();
        changed_face.fonts = next_text
            .fonts
            .iter()
            .map(|font| Font::new(font.as_ref().to_vec()).unwrap())
            .collect();
        assert!(t != &changed_face, "a different Font invalidates paint");
    }
}
