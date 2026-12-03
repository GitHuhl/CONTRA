//! Per-entry CPU fallback. An entry the pass refuses for what it paints (a
//! vector, a colour glyph run, an image the device cannot hold) is
//! rasterised alone by `vello_cpu`, at device resolution and cropped to its
//! reach, and drawn as an image in its place; a clip nested past what an
//! instance carries is rasterised with everything inside it. The rest of
//! the frame stays on the GPU. Frames with more than [`PASS_LIMIT`] patched
//! spans flush sequentially across multiple GPU render passes, reusing the
//! bounded patch pool per pass instead of falling back to whole-frame CPU.
//! Only what the pass cannot draw around (a malformed layer, an exhausted
//! budget, a backdrop inside a deep clip) still sends the frame to the CPU.

use super::Reason;
use super::layer::{Bind, Run};
use crate::kurbo::{Affine, Point, Rect};
use morf_geometry::{Path, RoundedRect};
use morf_scene::{Fit, Layer, Paint, Painted};
use rustc_hash::FxHashSet;
use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

/// Maximum distinct patched spans bound in a single GPU render pass: frames
/// with more flush sequentially across multiple passes, reusing the bounded
/// patch pool per pass.
pub(super) const PASS_LIMIT: usize = 64;

/// Maximum CPU-side RGBA pixel bytes kept in `Patches::kept` across frames
/// so very large frames do not pin unbounded memory.
const CACHE_BYTES: usize = 32 << 20;

/// A refused span of the list and the entries drawn in its place: the
/// image, then one empty entry for each other entry, so the list keeps its
/// length and its damage stays per entry.
struct Patch {
    span: Vec<Painted>,
    transform: Affine,
    size: [u32; 2],
    drawn: Vec<Painted>,
    bytes: usize,
    used: bool,
}

#[derive(Default)]
pub(super) struct Patches {
    kept: Vec<Patch>,
    /// Total RGBA pixel bytes currently held by `kept`.
    kept_bytes: usize,
    /// The spans patched last frame: tried first, so a steady frame walks
    /// its list once.
    last: Vec<Range<usize>>,
    /// Data pointers of patched `Arc<[u8]>` pixel buffers active this frame,
    /// so the quad pass can identify patch runs when batching passes.
    active: FxHashSet<usize>,
    resources: vello_cpu::Resources,
    cache: crate::Cache,
}

impl Patches {
    /// `paint` with last frame's patches applied where their spans are
    /// unchanged.
    pub(super) fn begin<'a>(
        &mut self,
        paint: &'a [Painted],
        transform: Affine,
        size: [u32; 2],
    ) -> Cow<'a, [Painted]> {
        for patch in &mut self.kept {
            patch.used = false;
        }
        self.active.clear();
        let mut list = Cow::Borrowed(paint);
        for span in std::mem::take(&mut self.last) {
            let Some(entries) = paint.get(span.clone()) else {
                continue;
            };
            if let Some(drawn) = self.find(entries, transform, size).map(|patch| {
                patch.used = true;
                patch.drawn.clone()
            }) {
                Self::record_active(&mut self.active, &drawn);
                list.to_mut()[span.clone()].clone_from_slice(&drawn);
                self.last.push(span);
            }
        }
        list
    }

    /// Patch what entry `index` of `list`, refused for `reason`, stands
    /// for; whether it could be.
    pub(super) fn patch(
        &mut self,
        list: &mut Cow<'_, [Painted]>,
        index: usize,
        reason: Reason,
        transform: Affine,
        size: [u32; 2],
    ) -> bool {
        if !matches!(
            reason,
            Reason::Text | Reason::Image | Reason::ImageSize | Reason::Vector | Reason::ClipDepth
        ) || self.last.iter().any(|s| s.contains(&index))
        {
            return false;
        }
        let Some(span) = span(list, index) else {
            return false;
        };
        let entries = &list[span.clone()];
        let cached = self.find(entries, transform, size).map(|patch| {
            patch.used = true;
            patch.drawn.clone()
        });
        let Some(drawn) = cached.or_else(|| self.raster(entries, transform, size)) else {
            return false;
        };
        Self::record_active(&mut self.active, &drawn);
        list.to_mut()[span.clone()].clone_from_slice(&drawn);
        self.last
            .retain(|s| s.end <= span.start || s.start >= span.end);
        self.last.push(span);
        true
    }

    /// Forget the rasters this frame did not use.
    pub(super) fn end(&mut self) {
        self.kept.retain(|patch| patch.used);
        self.kept_bytes = self.kept.iter().map(|p| p.bytes).sum();
    }

    /// How many spans the last frame drew from a raster.
    pub(super) fn count(&self) -> usize {
        self.last.len()
    }

    /// Whether `rgba` belongs to a span patched in the current frame.
    pub(super) fn is_patch(&self, rgba: &Arc<[u8]>) -> bool {
        self.active.contains(&(rgba.as_ptr() as usize))
    }

    fn record_active(active: &mut FxHashSet<usize>, drawn: &[Painted]) {
        if let Some(Painted {
            paint: Paint::Image { image, .. },
            ..
        }) = drawn.first()
        {
            active.insert(image.rgba.as_ptr() as usize);
        }
    }

    /// `span` rasterised and kept; what is drawn in its place.
    fn raster(
        &mut self,
        span: &[Painted],
        transform: Affine,
        size: [u32; 2],
    ) -> Option<Vec<Painted>> {
        let (pixels, rect) =
            crate::raster_alone(span, transform, size, &mut self.resources, &mut self.cache)
                .ok()??;
        let bytes = pixels.rgba.len();
        let image = image_entry(&span[0], pixels, transform, rect)?;
        let mut drawn = Vec::with_capacity(span.len());
        drawn.push(image);
        drawn.extend(span[1..].iter().map(empty));
        if self.kept_bytes.saturating_add(bytes) <= CACHE_BYTES {
            self.kept_bytes += bytes;
            self.kept.push(Patch {
                span: span.to_vec(),
                transform,
                size,
                drawn: drawn.clone(),
                bytes,
                used: true,
            });
        }
        Some(drawn)
    }

    fn find(&mut self, span: &[Painted], transform: Affine, size: [u32; 2]) -> Option<&mut Patch> {
        self.kept
            .iter_mut()
            .find(|p| p.transform == transform && p.size == size && p.span == span)
    }
}

/// Partition `runs` on `surface` into sequential GPU render-pass ranges so
/// each pass binds at most `limit` distinct patch textures (at least 1).
/// Always returns at least one range so an empty frame still clears.
pub(super) fn pass_ranges(
    runs: &[Run],
    surface: u16,
    limit: usize,
    mut patch_id: impl FnMut(&Bind) -> Option<usize>,
) -> Vec<Range<usize>> {
    let limit = limit.max(1);
    let mut out = Vec::new();
    let mut start = 0;
    let mut batch_patches = FxHashSet::default();
    for (k, run) in runs.iter().enumerate() {
        if run.surface != surface {
            continue;
        }
        if let Some(id) = patch_id(&run.bind) {
            if !batch_patches.contains(&id) && batch_patches.len() >= limit {
                out.push(start..k);
                start = k;
                batch_patches.clear();
            }
            batch_patches.insert(id);
        }
    }
    if start < runs.len() || out.is_empty() {
        out.push(start..runs.len());
    }
    out
}

/// What a refusal at `index` stands for: a clip with everything up to its
/// `Unclip`, or the entry alone.
fn span(list: &[Painted], index: usize) -> Option<Range<usize>> {
    if list[index].layer != Layer::Clip {
        return Some(index..index + 1);
    }
    let mut depth = 0_usize;
    for (i, p) in list.iter().enumerate().skip(index) {
        match p.layer {
            Layer::Clip => depth += 1,
            Layer::Unclip => {
                depth -= 1;
                if depth == 0 {
                    return Some(index..i + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// An entry that draws nothing, for `p`'s place in a patched span.
fn empty(p: &Painted) -> Painted {
    Painted {
        key: p.key.clone(),
        layer: Layer::Fill,
        path: Arc::default(),
        paint: Paint::Solid(morf_scene::Color::oklcha(0., 0., 0., 0.)),
        rect: None,
        offset: Point::ZERO,
        transform: Affine::IDENTITY,
        width: 0.,
        cap: crate::kurbo::Cap::Round,
        join: crate::kurbo::Join::Round,
        blur: 0.,
        text: None,
    }
}

/// An entry painting `pixels` over device rect `[x, y, w, h]`, pixel for
/// pixel, in `entry`'s place.
fn image_entry(
    entry: &Painted,
    pixels: morf_scene::Image,
    transform: Affine,
    [x, y, w, h]: [u32; 4],
) -> Option<Painted> {
    let device = Rect::new(
        f64::from(x),
        f64::from(y),
        f64::from(x + w),
        f64::from(y + h),
    );
    let r = transform.inverse().transform_rect_bbox(device);
    if ![r.x0, r.y0, r.x1, r.y1].iter().all(|v| v.is_finite()) {
        return None;
    }
    Some(Painted {
        key: entry.key.clone(),
        layer: Layer::Fill,
        path: Arc::new(Path::polyline(
            [(r.x0, r.y0), (r.x1, r.y0), (r.x1, r.y1), (r.x0, r.y1)].map(Point::from),
            true,
        )),
        paint: Paint::Image {
            image: Arc::new(pixels),
            fit: Fit::Fill,
        },
        rect: Some(RoundedRect::new(r, 0.).ok()?),
        offset: Point::ZERO,
        transform: Affine::IDENTITY,
        width: 0.,
        cap: crate::kurbo::Cap::Round,
        join: crate::kurbo::Join::Round,
        blur: 0.,
        text: None,
    })
}

#[cfg(test)]
mod tests {
    use super::{PASS_LIMIT, Patches, pass_ranges};
    use crate::kurbo::{Affine, Rect, Shape as _};
    use crate::quad::layer::{Bind, Compose, Run};
    use crate::quad::list::Instances;
    use morf_scene::prelude::*;
    use morf_scene::{Vector, VectorCommand};
    use rustc_hash::FxHashSet;
    use std::sync::Arc;

    fn vector_block(i: usize) -> El {
        let x = f64::from((i % 16) as u32 * 14 + 4);
        let y = f64::from((i / 16) as u32 * 14 + 4);
        let vector = Arc::new(
            Vector::new(
                8.,
                8.,
                vec![VectorCommand::Fill {
                    path: Rect::new(0., 0., 8., 8.).to_path(0.01),
                    transform: Affine::IDENTITY,
                    brush: crate::peniko::Brush::Solid(crate::peniko::Color::from_rgba8(
                        ((i * 3) % 256) as u8,
                        200,
                        80,
                        255,
                    )),
                    brush_transform: Affine::IDENTITY,
                    rule: crate::peniko::Fill::NonZero,
                }],
            )
            .expect("vector"),
        );
        block(8., 8.).fill(Fill::Vector(vector, Fit::Fill)).at(x, y)
    }

    #[test]
    fn patches_accept_more_than_pass_limit_spans() {
        let total = PASS_LIMIT + 16;
        let size = [256, 256];
        let children: Vec<El> = (0..total).map(vector_block).collect();
        let paint = morf_scene::resolve(
            &SceneSpec::new(stack(children).size(256., 256.)).offered(Size::new(256., 256.)),
        )
        .expect("resolves")
        .paint;

        let mut patches = Patches::default();
        let mut cpu = Instances::new(1024, 4);
        cpu.walk.size = size;

        let mut list = patches.begin(&paint, Affine::IDENTITY, size);
        loop {
            cpu.begin(list.len());
            match cpu.build(&list, Affine::IDENTITY, &|_, _| true, None) {
                Ok(_) => break,
                Err(super::super::Error::Unsupported { index, reason }) => {
                    assert!(
                        patches.patch(&mut list, index, reason, Affine::IDENTITY, size),
                        "span {index} ({reason}) should patch past PASS_LIMIT ({PASS_LIMIT})"
                    );
                }
                Err(other) => panic!("unexpected error: {other}"),
            }
        }
        patches.end();

        assert_eq!(patches.count(), total);
        assert_eq!(list.len(), paint.len());

        let batches = pass_ranges(&cpu.layers.runs, 0, PASS_LIMIT, |bind| match bind {
            Bind::Image(image) if patches.is_patch(&image.rgba) => {
                Some(image.rgba.as_ptr() as usize)
            }
            _ => None,
        });
        assert_eq!(batches.len(), 2, "80 patched spans split into 64 + 16");
        assert_eq!(batches[0].start, 0);
        assert_eq!(batches[0].end, batches[1].start);
        assert_eq!(batches[1].end, cpu.layers.runs.len());

        // Steady frame: all cached patches apply up front and build in one walk.
        let steady = patches.begin(&paint, Affine::IDENTITY, size);
        cpu.begin(steady.len());
        cpu.build(&steady, Affine::IDENTITY, &|_, _| true, None)
            .expect("steady frame with >64 patched spans builds without retry");
        patches.end();
        assert_eq!(patches.count(), total);
        assert_eq!(&*steady, &*list);
    }

    #[test]
    fn pass_ranges_preserves_order_and_splits_at_limit() {
        assert_eq!(pass_ranges(&[], 0, PASS_LIMIT, |_| None), vec![0..0]);

        let make_img = |val: u8| {
            Bind::Image(
                morf_scene::Image::rgba(1, 1, vec![val, val, val, 255]).expect("valid 1x1 image"),
            )
        };

        // 2 * PASS_LIMIT + 5 distinct patch runs interleaved with non-patch
        // and offscreen runs must split into 3 contiguous passes.
        let total_patches = 2 * PASS_LIMIT + 5;
        let mut runs = Vec::new();
        for i in 0..total_patches {
            if i % 7 == 0 {
                runs.push(Run {
                    start: runs.len() as u32,
                    surface: 0,
                    bind: Bind::None,
                    compose: Compose::Over,
                });
            }
            if i % 11 == 0 {
                runs.push(Run {
                    start: runs.len() as u32,
                    surface: 1,
                    bind: make_img((i % 250) as u8),
                    compose: Compose::Over,
                });
            }
            runs.push(Run {
                start: runs.len() as u32,
                surface: 0,
                bind: make_img((i % 250) as u8),
                compose: Compose::Over,
            });
        }

        let batches = pass_ranges(&runs, 0, PASS_LIMIT, |bind| match bind {
            Bind::Image(img) => Some(img.rgba.as_ptr() as usize),
            _ => None,
        });
        assert_eq!(batches.len(), 3);
        assert_eq!(batches[0].start, 0);
        for pair in batches.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
        }
        assert_eq!(batches.last().expect("non-empty").end, runs.len());

        for batch in &batches {
            let distinct: FxHashSet<usize> = runs[batch.clone()]
                .iter()
                .filter(|r| r.surface == 0)
                .filter_map(|r| match &r.bind {
                    Bind::Image(img) => Some(img.rgba.as_ptr() as usize),
                    _ => None,
                })
                .collect();
            assert!(distinct.len() <= PASS_LIMIT);
        }
    }
}
