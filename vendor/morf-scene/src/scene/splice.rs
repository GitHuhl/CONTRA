//! Live in-place span splicing for retained subtrees.
//!
//! During a [`Walk`](super::Walk), newly painted nodes append into a small
//! fresh buffer while reused [`MemoSpan`](super::MemoSpan) subtrees record an
//! O(1) range reference into the previous [`ResolvedScene`](super::ResolvedScene)
//! instead of cloning every [`Painted`] and [`ResolvedSurface`] entry.
//!
//! Once the walk succeeds, if the previous scene is uniquely owned (the common
//! live-frame case when no external `scene_snapshot` is held), [`PaintPlan`]
//! and [`SurfacePlan`] splice only the changed gaps directly into the previous
//! scene's `Vec<Painted>` and `Vec<ResolvedSurface>` buffers—leaving unchanged
//! retained spans untouched in place with zero `Painted::clone()` calls and
//! zero `Arc` refcount churn. When the previous scene is shared, they fall back
//! to cloning only the referenced ranges into the spare buffers.

use std::ops::Range;
use std::sync::Arc;

use morf_geometry::{Rect, Vec2};
use morf_layout::Id;
use rustc_hash::FxHashMap as HashMap;

use super::{Painted, PlacedPath, ResolvedSurface};

/// Two clip rectangles' overlap, as [`Walk::clip`](super::Walk) narrows them.
pub(super) fn meet(a: Rect, b: Rect) -> Rect {
    Rect::new(
        a.x0.max(b.x0),
        a.y0.max(b.y0),
        a.x1.min(b.x1),
        a.y1.min(b.y1),
    )
}

/// Shift a single [`Painted`] entry by `d` in place without cloning.
fn shift_painted_in_place(p: &mut Painted, d: Vec2) {
    if d != Vec2::ZERO {
        match &mut p.text {
            Some(t) => t.origin += d,
            // A pathless marker (an `Unclip`, a `Blend`) stands nowhere.
            None if p.path.commands.is_empty() => {}
            None => p.offset += d,
        }
    }
}

/// Shift a single [`ResolvedSurface`] by `d` in place without cloning.
///
/// The clips of `kept` outer ancestors stay put so content scrolling under a
/// viewport keeps the viewport's clip fixed while its own clips move with it.
fn shift_surface_in_place(
    s: &mut ResolvedSurface,
    d: Vec2,
    kept: usize,
    lists: &mut Vec<(*const [PlacedPath], Arc<[PlacedPath]>)>,
) {
    if d == Vec2::ZERO {
        return;
    }
    s.frame.x += d.x;
    s.frame.y += d.y;
    s.bounds = s.bounds.map(|b| b + d);
    s.offset += d;
    let (Some(list), Some(rects)) = (&s.clip_path, &s.clip_rects) else {
        return;
    };
    if rects.len() <= kept {
        return;
    }
    let rects: Arc<[Rect]> = rects
        .iter()
        .enumerate()
        .map(|(i, r)| if i < kept { *r } else { *r + d })
        .collect();
    s.clip = rects.iter().copied().reduce(meet);
    s.clip_rects = Some(rects);
    let at = Arc::as_ptr(list);
    s.clip_path = Some(
        if let Some((_, moved)) = lists.iter().find(|(p, _)| std::ptr::eq(*p, at)) {
            moved.clone()
        } else {
            let moved: Arc<[PlacedPath]> = list
                .iter()
                .enumerate()
                .map(|(i, (p, o))| (p.clone(), if i < kept { *o } else { *o + d }))
                .collect();
            lists.push((at, moved.clone()));
            moved
        },
    );
}

/// Maximum number of length-changing gaps before switching from in-place
/// `Vec::splice` to a single-pass linear move into the spare buffer.
const MAX_INPLACE_LENGTH_SPLICES: usize = 8;

/// One contiguous segment in the planned paint stream.
#[derive(Clone, Debug)]
enum PaintSeg {
    /// Freshly painted entries stored in `PaintPlan::fresh[range]`.
    Fresh(Range<usize>),
    /// Retained entries from `prev.paint[range]`, shifted by `shift`.
    Reuse { range: Range<usize>, shift: Vec2 },
}

impl PaintSeg {
    fn len(&self) -> usize {
        match self {
            Self::Fresh(r) | Self::Reuse { range: r, .. } => r.len(),
        }
    }
}

/// Deferred paint stream built during a walk and finalized either by in-place
/// splicing into an owned previous scene or by materializing from a borrowed
/// previous scene.
pub(super) struct PaintPlan {
    fresh: Vec<Painted>,
    segs: Vec<PaintSeg>,
    len: usize,
}

impl PaintPlan {
    pub(super) fn new(mut fresh: Vec<Painted>) -> Self {
        fresh.clear();
        Self {
            fresh,
            segs: Vec::new(),
            len: 0,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn push(&mut self, p: Painted) {
        let idx = self.fresh.len();
        self.fresh.push(p);
        if let Some(PaintSeg::Fresh(r)) = self.segs.last_mut()
            && r.end == idx
        {
            r.end += 1;
        } else {
            self.segs.push(PaintSeg::Fresh(idx..idx + 1));
        }
        self.len += 1;
    }

    pub(super) fn last_mut(&mut self) -> Option<&mut Painted> {
        match self.segs.last() {
            Some(PaintSeg::Fresh(r)) if !r.is_empty() => self.fresh.get_mut(r.end - 1),
            _ => None,
        }
    }

    pub(super) fn push_reuse(&mut self, range: Range<usize>, shift: Vec2) {
        if range.is_empty() {
            return;
        }
        let count = range.len();
        if let Some(PaintSeg::Reuse {
            range: prev,
            shift: prev_shift,
        }) = self.segs.last_mut()
            && prev.end == range.start
            && *prev_shift == shift
        {
            prev.end = range.end;
        } else {
            self.segs.push(PaintSeg::Reuse { range, shift });
        }
        self.len += count;
    }

    /// Move the freshly pushed tail `tail_start..self.len` so it sits at `at`,
    /// matching `paint[at..].rotate_right(self.len - tail_start)`.
    pub(super) fn rotate_tail_to(&mut self, at: usize, tail_start: usize) {
        let tail_len = self.len.saturating_sub(tail_start);
        if tail_len == 0 || at >= tail_start {
            return;
        }
        // `border_ramp` only pushes fresh entries between `tail_start` and now.
        let tail_range = match self.segs.last_mut() {
            Some(PaintSeg::Fresh(r)) if r.len() >= tail_len => {
                let range = (r.end - tail_len)..r.end;
                r.end -= tail_len;
                if r.start == r.end {
                    self.segs.pop();
                }
                range
            }
            _ => unreachable!("border_ramp tail is always freshly painted"),
        };
        let mut pos = 0usize;
        let mut insert_idx = self.segs.len();
        for (i, seg) in self.segs.iter().enumerate() {
            let n = seg.len();
            if pos == at {
                insert_idx = i;
                break;
            }
            if at < pos + n {
                let off = at - pos;
                let (left, right) = match self.segs[i].clone() {
                    PaintSeg::Fresh(r) => (
                        PaintSeg::Fresh(r.start..r.start + off),
                        PaintSeg::Fresh(r.start + off..r.end),
                    ),
                    PaintSeg::Reuse { range: r, shift } => (
                        PaintSeg::Reuse {
                            range: r.start..r.start + off,
                            shift,
                        },
                        PaintSeg::Reuse {
                            range: r.start + off..r.end,
                            shift,
                        },
                    ),
                };
                self.segs[i] = left;
                self.segs.insert(i + 1, PaintSeg::Fresh(tail_range));
                self.segs.insert(i + 2, right);
                return;
            }
            pos += n;
        }
        self.segs.insert(insert_idx, PaintSeg::Fresh(tail_range));
    }

    /// Drop every entry at logical index `>= start` matching `pred` without
    /// cloning retained spans. Returns `true` if at least one entry was dropped.
    pub(super) fn extract_if_from(
        &mut self,
        start: usize,
        prev_paint: Option<&[Painted]>,
        pred: impl Fn(&Painted) -> bool,
    ) -> bool {
        if start >= self.len {
            return false;
        }
        let mut pos = 0usize;
        let mut removed = 0usize;
        let old_segs = std::mem::take(&mut self.segs);
        self.segs.reserve(old_segs.len());
        for seg in old_segs {
            let n = seg.len();
            if pos + n <= start {
                self.segs.push(seg);
                pos += n;
                continue;
            }
            let keep_prefix = start.saturating_sub(pos);
            match seg {
                PaintSeg::Fresh(r) => {
                    let mut run_start = r.start;
                    for idx in (r.start + keep_prefix)..r.end {
                        if pred(&self.fresh[idx]) {
                            if run_start < idx {
                                self.segs.push(PaintSeg::Fresh(run_start..idx));
                            }
                            run_start = idx + 1;
                            removed += 1;
                        }
                    }
                    if run_start < r.end {
                        self.segs.push(PaintSeg::Fresh(run_start..r.end));
                    }
                }
                PaintSeg::Reuse { range, shift } => {
                    let prev = prev_paint.expect("reuse segment requires previous paint");
                    let mut run_start = range.start;
                    for (idx, p) in prev
                        .iter()
                        .enumerate()
                        .take(range.end)
                        .skip(range.start + keep_prefix)
                    {
                        if pred(p) {
                            if run_start < idx {
                                self.segs.push(PaintSeg::Reuse {
                                    range: run_start..idx,
                                    shift,
                                });
                            }
                            run_start = idx + 1;
                            removed += 1;
                        }
                    }
                    if run_start < range.end {
                        self.segs.push(PaintSeg::Reuse {
                            range: run_start..range.end,
                            shift,
                        });
                    }
                }
            }
            pos += n;
        }
        self.len -= removed;
        removed > 0
    }

    /// Whether `self.fresh` is referenced in strictly ascending, non-overlapping order.
    fn fresh_monotonic(&self) -> bool {
        let mut cursor = 0usize;
        for seg in &self.segs {
            if let PaintSeg::Fresh(r) = seg {
                if r.start < cursor {
                    return false;
                }
                cursor = r.end;
            }
        }
        true
    }

    /// Whether `self.segs` is simply the entire `self.fresh` buffer in order.
    fn is_pure_fresh_in_order(&self) -> bool {
        match self.segs.as_slice() {
            [] => self.fresh.is_empty(),
            [PaintSeg::Fresh(r)] => r.start == 0 && r.end == self.fresh.len(),
            _ => false,
        }
    }

    /// Splice the planned paint stream directly into the uniquely owned
    /// `prev` buffer, returning `(new_paint, recycled_buffer)`.
    pub(super) fn apply_in_place(mut self, mut prev: Vec<Painted>) -> (Vec<Painted>, Vec<Painted>) {
        if self.is_pure_fresh_in_order() {
            prev.clear();
            return (self.fresh, prev);
        }
        let has_reuse = self
            .segs
            .iter()
            .any(|s| matches!(s, PaintSeg::Reuse { .. }));
        if !has_reuse {
            let out = self.materialize(None);
            prev.clear();
            return (out, prev);
        }

        // Check if all Reuse ranges are strictly monotonic and non-overlapping.
        let mut prev_cursor = 0usize;
        let mut monotonic = true;
        for seg in &self.segs {
            if let PaintSeg::Reuse { range, .. } = seg {
                if range.start < prev_cursor {
                    monotonic = false;
                    break;
                }
                prev_cursor = range.end;
            }
        }

        let fresh_ordered = self.fresh_monotonic();
        if monotonic {
            // Partition `prev` into gaps separated by Reuse segments.
            let mut gaps: Vec<(Range<usize>, Range<usize>, usize)> = Vec::new();
            let mut gap_prev_start = 0usize;
            let mut gap_seg_start = 0usize;
            let mut gap_fresh_len = 0usize;
            let mut length_changes = 0usize;
            for (i, seg) in self.segs.iter().enumerate() {
                match seg {
                    PaintSeg::Fresh(r) => gap_fresh_len += r.len(),
                    PaintSeg::Reuse { range, .. } => {
                        let old_gap = gap_prev_start..range.start;
                        if old_gap.len() != gap_fresh_len {
                            length_changes += 1;
                        }
                        gaps.push((old_gap, gap_seg_start..i, gap_fresh_len));
                        gap_prev_start = range.end;
                        gap_seg_start = i + 1;
                        gap_fresh_len = 0;
                    }
                }
            }
            let tail_gap = gap_prev_start..prev.len();
            if tail_gap.len() != gap_fresh_len {
                length_changes += 1;
            }
            gaps.push((tail_gap, gap_seg_start..self.segs.len(), gap_fresh_len));

            if length_changes == 0 {
                // Fast path: every retained span stays at its exact index.
                // Zero clones, zero memmoves, zero Arc refcount ops on retained spans.
                if fresh_ordered {
                    let mut fresh_iter = self.fresh.drain(..);
                    let mut fresh_pos = 0usize;
                    let mut dst = 0usize;
                    for seg in &self.segs {
                        match seg {
                            PaintSeg::Fresh(r) => {
                                for _ in fresh_pos..r.start {
                                    let _ = fresh_iter.next();
                                }
                                for slot in &mut prev[dst..dst + r.len()] {
                                    *slot = fresh_iter.next().expect("fresh index in bounds");
                                }
                                fresh_pos = r.end;
                                dst += r.len();
                            }
                            PaintSeg::Reuse { range, shift } => {
                                if *shift != Vec2::ZERO {
                                    for p in &mut prev[range.clone()] {
                                        shift_painted_in_place(p, *shift);
                                    }
                                }
                                dst += range.len();
                            }
                        }
                    }
                    drop(fresh_iter);
                    return (prev, self.fresh);
                }
                let mut fresh_slots: Vec<Option<Painted>> =
                    self.fresh.drain(..).map(Some).collect();
                let mut dst = 0usize;
                for seg in &self.segs {
                    match seg {
                        PaintSeg::Fresh(r) => {
                            for (slot, idx) in prev[dst..dst + r.len()].iter_mut().zip(r.clone()) {
                                *slot = fresh_slots[idx].take().expect("fresh index unique");
                            }
                            dst += r.len();
                        }
                        PaintSeg::Reuse { range, shift } => {
                            if *shift != Vec2::ZERO {
                                for p in &mut prev[range.clone()] {
                                    shift_painted_in_place(p, *shift);
                                }
                            }
                            dst += range.len();
                        }
                    }
                }
                return (prev, self.fresh);
            }

            if length_changes <= MAX_INPLACE_LENGTH_SPLICES {
                // In-place splice path: shift moved Reuse ranges first (while
                // original indices hold), then splice gaps right-to-left.
                for seg in &self.segs {
                    if let PaintSeg::Reuse { range, shift } = seg
                        && *shift != Vec2::ZERO
                    {
                        for p in &mut prev[range.clone()] {
                            shift_painted_in_place(p, *shift);
                        }
                    }
                }
                let mut fresh_slots: Vec<Option<Painted>> =
                    self.fresh.drain(..).map(Some).collect();
                for (old_gap, seg_range, fresh_len) in gaps.into_iter().rev() {
                    if old_gap.is_empty() && fresh_len == 0 {
                        continue;
                    }
                    if old_gap.len() == fresh_len {
                        let mut dst = old_gap.start;
                        for seg in &self.segs[seg_range] {
                            let PaintSeg::Fresh(r) = seg else {
                                unreachable!("gap contains only Fresh segments");
                            };
                            for idx in r.clone() {
                                prev[dst] = fresh_slots[idx].take().expect("fresh index unique");
                                dst += 1;
                            }
                        }
                    } else {
                        let segs = &self.segs[seg_range];
                        let fresh_iter = segs.iter().flat_map(|seg| {
                            let PaintSeg::Fresh(r) = seg else {
                                unreachable!("gap contains only Fresh segments");
                            };
                            r.clone()
                        });
                        // Collect only this gap's moved items (tiny) so `fresh_slots`
                        // is not borrowed across `splice`.
                        let mut replacement = Vec::with_capacity(fresh_len);
                        for idx in fresh_iter {
                            replacement.push(fresh_slots[idx].take().expect("fresh index unique"));
                        }
                        prev.splice(old_gap, replacement);
                    }
                }
                return (prev, self.fresh);
            }

            // Many length-changing gaps: single-pass O(N) linear move via drain.
            let mut out = Vec::with_capacity(self.len);
            let mut prev_drain = prev.drain(..);
            let mut prev_pos = 0usize;
            let mut fresh_slots: Vec<Option<Painted>> = self.fresh.drain(..).map(Some).collect();
            for seg in &self.segs {
                match seg {
                    PaintSeg::Fresh(r) => {
                        for idx in r.clone() {
                            out.push(fresh_slots[idx].take().expect("fresh index unique"));
                        }
                    }
                    PaintSeg::Reuse { range, shift } => {
                        for _ in prev_pos..range.start {
                            let _ = prev_drain.next();
                        }
                        for _ in 0..range.len() {
                            let mut p = prev_drain.next().expect("prev range in bounds");
                            shift_painted_in_place(&mut p, *shift);
                            out.push(p);
                        }
                        prev_pos = range.end;
                    }
                }
            }
            drop(prev_drain);
            return (out, prev);
        }

        // Non-monotonic Reuse (e.g. reordered keyed children): check disjointness.
        let mut ranges: Vec<(usize, usize)> = self
            .segs
            .iter()
            .filter_map(|s| match s {
                PaintSeg::Reuse { range, .. } => Some((range.start, range.end)),
                PaintSeg::Fresh(_) => None,
            })
            .collect();
        ranges.sort_unstable();
        let disjoint = ranges.windows(2).all(|w| w[0].1 <= w[1].0);
        if disjoint {
            let mut prev_slots: Vec<Option<Painted>> = prev.drain(..).map(Some).collect();
            let mut fresh_slots: Vec<Option<Painted>> = self.fresh.drain(..).map(Some).collect();
            let mut out = Vec::with_capacity(self.len);
            for seg in &self.segs {
                match seg {
                    PaintSeg::Fresh(r) => {
                        for idx in r.clone() {
                            out.push(fresh_slots[idx].take().expect("fresh index unique"));
                        }
                    }
                    PaintSeg::Reuse { range, shift } => {
                        for idx in range.clone() {
                            let mut p = prev_slots[idx].take().expect("disjoint prev range");
                            shift_painted_in_place(&mut p, *shift);
                            out.push(p);
                        }
                    }
                }
            }
            return (out, prev);
        }

        // Overlapping manual duplicate memo IDs: safe clone fallback.
        let out = self.materialize(Some(&prev));
        prev.clear();
        (out, prev)
    }

    /// Materialize the paint list when the previous scene is borrowed or absent.
    pub(super) fn materialize(mut self, prev: Option<&[Painted]>) -> Vec<Painted> {
        if self.is_pure_fresh_in_order() {
            return self.fresh;
        }
        let mut fresh_slots: Vec<Option<Painted>> = self.fresh.drain(..).map(Some).collect();
        let mut out = Vec::with_capacity(self.len);
        for seg in &self.segs {
            match seg {
                PaintSeg::Fresh(r) => {
                    for idx in r.clone() {
                        out.push(fresh_slots[idx].take().expect("fresh index unique"));
                    }
                }
                PaintSeg::Reuse { range, shift } => {
                    let prev = prev.expect("reuse segment requires previous paint");
                    for p in &prev[range.clone()] {
                        let mut p = p.clone();
                        shift_painted_in_place(&mut p, *shift);
                        out.push(p);
                    }
                }
            }
        }
        out
    }
}

/// One contiguous segment in the planned surface list.
#[derive(Clone, Debug)]
enum SurfaceSeg {
    Fresh(Range<usize>),
    Reuse {
        range: Range<usize>,
        shift: Vec2,
        outer_clips: usize,
    },
}

/// Deferred surface stream built during a walk and finalized either by in-place
/// splicing into an owned previous scene or by materializing from a borrowed
/// previous scene.
pub(super) struct SurfacePlan {
    fresh: Vec<ResolvedSurface>,
    segs: Vec<SurfaceSeg>,
    len: usize,
}

/// What [`apply_in_place`](SurfacePlan::apply_in_place) hands back: the
/// spliced surfaces and their index, the buffers to recycle, and whether
/// the hit geometry is unchanged.
type SurfaceSplice = (
    Vec<ResolvedSurface>,
    HashMap<Id, usize>,
    Vec<ResolvedSurface>,
    HashMap<Id, usize>,
    bool,
);

impl SurfacePlan {
    pub(super) fn new(mut fresh: Vec<ResolvedSurface>) -> Self {
        fresh.clear();
        Self {
            fresh,
            segs: Vec::new(),
            len: 0,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn push(&mut self, s: ResolvedSurface) {
        let idx = self.fresh.len();
        self.fresh.push(s);
        if let Some(SurfaceSeg::Fresh(r)) = self.segs.last_mut()
            && r.end == idx
        {
            r.end += 1;
        } else {
            self.segs.push(SurfaceSeg::Fresh(idx..idx + 1));
        }
        self.len += 1;
    }

    pub(super) fn push_reuse(&mut self, range: Range<usize>, shift: Vec2, outer_clips: usize) {
        if range.is_empty() {
            return;
        }
        let count = range.len();
        if let Some(SurfaceSeg::Reuse {
            range: prev,
            shift: prev_shift,
            outer_clips: prev_clips,
        }) = self.segs.last_mut()
            && prev.end == range.start
            && *prev_shift == shift
            && *prev_clips == outer_clips
        {
            prev.end = range.end;
        } else {
            self.segs.push(SurfaceSeg::Reuse {
                range,
                shift,
                outer_clips,
            });
        }
        self.len += count;
    }

    fn is_pure_fresh_in_order(&self) -> bool {
        match self.segs.as_slice() {
            [] => self.fresh.is_empty(),
            [SurfaceSeg::Fresh(r)] => r.start == 0 && r.end == self.fresh.len(),
            _ => false,
        }
    }

    /// Splice the planned surfaces directly into the uniquely owned previous
    /// buffers, returning `(surfaces, at, recycled_surfaces, recycled_at, hit_unchanged)`.
    pub(super) fn apply_in_place(
        mut self,
        mut prev_surfaces: Vec<ResolvedSurface>,
        mut prev_at: HashMap<Id, usize>,
        mut spare_at: HashMap<Id, usize>,
    ) -> SurfaceSplice {
        if self.is_pure_fresh_in_order() {
            let hit_unchanged = prev_surfaces.len() == self.fresh.len()
                && prev_surfaces
                    .iter()
                    .zip(&self.fresh)
                    .all(|(a, b)| a.same_hit_geometry(b));
            spare_at.clear();
            rebuild_at(&self.fresh, &mut spare_at);
            prev_surfaces.clear();
            prev_at.clear();
            return (self.fresh, spare_at, prev_surfaces, prev_at, hit_unchanged);
        }

        let mut prev_cursor = 0usize;
        let mut monotonic = true;
        for seg in &self.segs {
            if let SurfaceSeg::Reuse { range, .. } = seg {
                if range.start < prev_cursor {
                    monotonic = false;
                    break;
                }
                prev_cursor = range.end;
            }
        }

        if monotonic {
            let mut gaps: Vec<(Range<usize>, Range<usize>, usize)> = Vec::new();
            let mut gap_prev_start = 0usize;
            let mut gap_seg_start = 0usize;
            let mut gap_fresh_len = 0usize;
            let mut length_changes = 0usize;
            for (i, seg) in self.segs.iter().enumerate() {
                match seg {
                    SurfaceSeg::Fresh(r) => gap_fresh_len += r.len(),
                    SurfaceSeg::Reuse { range, .. } => {
                        let old_gap = gap_prev_start..range.start;
                        if old_gap.len() != gap_fresh_len {
                            length_changes += 1;
                        }
                        gaps.push((old_gap, gap_seg_start..i, gap_fresh_len));
                        gap_prev_start = range.end;
                        gap_seg_start = i + 1;
                        gap_fresh_len = 0;
                    }
                }
            }
            let tail_gap = gap_prev_start..prev_surfaces.len();
            if tail_gap.len() != gap_fresh_len {
                length_changes += 1;
            }
            gaps.push((tail_gap, gap_seg_start..self.segs.len(), gap_fresh_len));

            if length_changes == 0 {
                // Fast path: every retained surface stays at its exact index.
                let mut fresh_iter = self.fresh.drain(..);
                let mut dst = 0usize;
                let mut keys_unchanged = true;
                let mut hit_unchanged = true;
                for seg in &self.segs {
                    match seg {
                        SurfaceSeg::Fresh(r) => {
                            for slot in &mut prev_surfaces[dst..dst + r.len()] {
                                let next = fresh_iter.next().expect("fresh surface in bounds");
                                keys_unchanged &= slot.key == next.key;
                                hit_unchanged &= slot.same_hit_geometry(&next);
                                *slot = next;
                            }
                            dst += r.len();
                        }
                        SurfaceSeg::Reuse {
                            range,
                            shift,
                            outer_clips,
                        } => {
                            if *shift != Vec2::ZERO {
                                hit_unchanged = false;
                                let mut lists = Vec::new();
                                for s in &mut prev_surfaces[range.clone()] {
                                    shift_surface_in_place(s, *shift, *outer_clips, &mut lists);
                                }
                            }
                            dst += range.len();
                        }
                    }
                }
                drop(fresh_iter);
                if !keys_unchanged {
                    rebuild_at(&prev_surfaces, &mut prev_at);
                }
                spare_at.clear();
                return (prev_surfaces, prev_at, self.fresh, spare_at, hit_unchanged);
            }

            if length_changes <= MAX_INPLACE_LENGTH_SPLICES {
                for seg in &self.segs {
                    if let SurfaceSeg::Reuse {
                        range,
                        shift,
                        outer_clips,
                    } = seg
                        && *shift != Vec2::ZERO
                    {
                        let mut lists = Vec::new();
                        for s in &mut prev_surfaces[range.clone()] {
                            shift_surface_in_place(s, *shift, *outer_clips, &mut lists);
                        }
                    }
                }
                let mut fresh_slots: Vec<Option<ResolvedSurface>> =
                    self.fresh.drain(..).map(Some).collect();
                for (old_gap, seg_range, fresh_len) in gaps.into_iter().rev() {
                    if old_gap.is_empty() && fresh_len == 0 {
                        continue;
                    }
                    if old_gap.len() == fresh_len {
                        let mut dst = old_gap.start;
                        for seg in &self.segs[seg_range] {
                            let SurfaceSeg::Fresh(r) = seg else {
                                unreachable!("gap contains only Fresh segments");
                            };
                            for idx in r.clone() {
                                prev_surfaces[dst] =
                                    fresh_slots[idx].take().expect("fresh index unique");
                                dst += 1;
                            }
                        }
                    } else {
                        let mut replacement = Vec::with_capacity(fresh_len);
                        for seg in &self.segs[seg_range] {
                            let SurfaceSeg::Fresh(r) = seg else {
                                unreachable!("gap contains only Fresh segments");
                            };
                            for idx in r.clone() {
                                replacement
                                    .push(fresh_slots[idx].take().expect("fresh index unique"));
                            }
                        }
                        prev_surfaces.splice(old_gap, replacement);
                    }
                }
                rebuild_at(&prev_surfaces, &mut prev_at);
                spare_at.clear();
                return (prev_surfaces, prev_at, self.fresh, spare_at, false);
            }

            let mut out = Vec::with_capacity(self.len);
            let mut prev_drain = prev_surfaces.drain(..);
            let mut prev_pos = 0usize;
            let mut fresh_iter = self.fresh.drain(..);
            for seg in &self.segs {
                match seg {
                    SurfaceSeg::Fresh(r) => {
                        for _ in 0..r.len() {
                            out.push(fresh_iter.next().expect("fresh surface in bounds"));
                        }
                    }
                    SurfaceSeg::Reuse {
                        range,
                        shift,
                        outer_clips,
                    } => {
                        for _ in prev_pos..range.start {
                            let _ = prev_drain.next();
                        }
                        let mut lists = Vec::new();
                        for _ in 0..range.len() {
                            let mut s = prev_drain.next().expect("prev surface in bounds");
                            shift_surface_in_place(&mut s, *shift, *outer_clips, &mut lists);
                            out.push(s);
                        }
                        prev_pos = range.end;
                    }
                }
            }
            drop(prev_drain);
            drop(fresh_iter);
            rebuild_at(&out, &mut prev_at);
            spare_at.clear();
            return (out, prev_at, prev_surfaces, spare_at, false);
        }

        // Non-monotonic Reuse: check disjointness.
        let mut ranges: Vec<(usize, usize)> = self
            .segs
            .iter()
            .filter_map(|s| match s {
                SurfaceSeg::Reuse { range, .. } => Some((range.start, range.end)),
                SurfaceSeg::Fresh(_) => None,
            })
            .collect();
        ranges.sort_unstable();
        let disjoint = ranges.windows(2).all(|w| w[0].1 <= w[1].0);
        if disjoint {
            let mut prev_slots: Vec<Option<ResolvedSurface>> =
                prev_surfaces.drain(..).map(Some).collect();
            let mut fresh_iter = self.fresh.drain(..);
            let mut out = Vec::with_capacity(self.len);
            for seg in &self.segs {
                match seg {
                    SurfaceSeg::Fresh(r) => {
                        for _ in 0..r.len() {
                            out.push(fresh_iter.next().expect("fresh surface in bounds"));
                        }
                    }
                    SurfaceSeg::Reuse {
                        range,
                        shift,
                        outer_clips,
                    } => {
                        let mut lists = Vec::new();
                        for idx in range.clone() {
                            let mut s = prev_slots[idx].take().expect("disjoint prev range");
                            shift_surface_in_place(&mut s, *shift, *outer_clips, &mut lists);
                            out.push(s);
                        }
                    }
                }
            }
            drop(fresh_iter);
            rebuild_at(&out, &mut prev_at);
            spare_at.clear();
            return (out, prev_at, prev_surfaces, spare_at, false);
        }

        let (out, at) = self.materialize(Some(&prev_surfaces), spare_at);
        prev_surfaces.clear();
        prev_at.clear();
        (out, at, prev_surfaces, prev_at, false)
    }

    /// Materialize the surface list and lookup table when the previous scene is
    /// borrowed or absent.
    pub(super) fn materialize(
        mut self,
        prev: Option<&[ResolvedSurface]>,
        mut at: HashMap<Id, usize>,
    ) -> (Vec<ResolvedSurface>, HashMap<Id, usize>) {
        at.clear();
        if self.is_pure_fresh_in_order() {
            rebuild_at(&self.fresh, &mut at);
            return (self.fresh, at);
        }
        let mut fresh_iter = self.fresh.drain(..);
        let mut out = Vec::with_capacity(self.len);
        for seg in &self.segs {
            match seg {
                SurfaceSeg::Fresh(r) => {
                    for _ in 0..r.len() {
                        out.push(fresh_iter.next().expect("fresh surface in bounds"));
                    }
                }
                SurfaceSeg::Reuse {
                    range,
                    shift,
                    outer_clips,
                } => {
                    let prev = prev.expect("reuse segment requires previous surfaces");
                    let mut lists = Vec::new();
                    for s in &prev[range.clone()] {
                        let mut s = s.clone();
                        shift_surface_in_place(&mut s, *shift, *outer_clips, &mut lists);
                        out.push(s);
                    }
                }
            }
        }
        rebuild_at(&out, &mut at);
        (out, at)
    }
}

fn rebuild_at(surfaces: &[ResolvedSurface], at: &mut HashMap<Id, usize>) {
    at.clear();
    at.reserve(surfaces.len());
    for (i, s) in surfaces.iter().enumerate() {
        at.insert(s.key.clone(), i);
    }
}
