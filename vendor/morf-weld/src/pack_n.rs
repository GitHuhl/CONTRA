//! Packing and spatial clustering for the N-shape GPU welding backend (`weld_n.wgsl`).
//!
//! Layout contract shared with `crates/morf-shaders/wgsl/weld_n.wgsl`:
//! - Uniform buffer (`WELD_N_UNIFORM_BYTES = 48`): 3 `vec4<f32>` lanes
//!   (`viewport`, `cfg`, `policy`), all 16-byte aligned.
//! - Source data texture (`Rgba32Float`): width = [`WELD_N_TEXELS_PER_SOURCE`] (6),
//!   height = `N` (`1..=MAX_SOURCES`), one row per source:
//!   - col 0: `(center.x, center.y, half.x, half.y)` in domain-local coordinates
//!   - col 1: `(radius, border_width, cos_angle, sin_angle)`
//!   - col 2: `fill0` Oklab + straight alpha
//!   - col 3: `fill1` Oklab + straight alpha
//!   - col 4: `border` Oklab + straight alpha
//!   - col 5: `(grad_start.x, grad_start.y, grad_proj.x, grad_proj.y)`

use crate::analytic::{AnalyticSource, AnalyticWeld};
use crate::{Brush, Channel, Color, Error, Geometry, MAX_SOURCES, Rect, Source, Weld};

/// Byte size of the `WeldNParams` uniform buffer (3 `vec4<f32>` lanes).
pub const WELD_N_UNIFORM_BYTES: usize = 48;
/// Width of the `Rgba32Float` source texture in texels (6 `vec4<f32>` per source).
pub const WELD_N_TEXELS_PER_SOURCE: u32 = 6;
/// Number of `f32` scalars stored per source row (`6 * 4 = 24`).
pub const WELD_N_SOURCE_FLOATS: usize = (WELD_N_TEXELS_PER_SOURCE as usize) * 4;
/// Byte stride of one source row in the `Rgba32Float` texture (`24 * 4 = 96`).
pub const WELD_N_SOURCE_BYTES: usize = WELD_N_SOURCE_FLOATS * 4;

/// Packed GPU inputs for a single `weld_n.wgsl` draw.
#[derive(Clone, Debug, PartialEq)]
pub struct PackedWeldN {
    pub domain: Rect,
    pub pixels: [u32; 2],
    pub source_count: u32,
    pub uniforms: [u8; WELD_N_UNIFORM_BYTES],
    pub texels_rgba32f: Vec<f32>,
}

impl PackedWeldN {
    /// Little-endian byte payload for uploading `texels_rgba32f` to an `Rgba32Float` texture.
    pub fn texel_bytes(&self) -> Vec<u8> {
        f32_slice_to_le_bytes(&self.texels_rgba32f)
    }
}

/// Convert a straight linear-light RGBA [`Color`] into Oklab `[L, a, b, alpha]`.
pub fn linear_rgba_to_oklab(color: Color) -> Result<[f32; 4], Error> {
    color.validate()?;
    let [r, g, b, a] = color.0;
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    Ok([
        (0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s) as f32,
        (1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s) as f32,
        (0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s) as f32,
        a as f32,
    ])
}

/// Returns `true` when `source` is an axis-aligned rounded rectangle with
/// GPU-compatible fill and border paints.
pub fn is_axis_aligned_rounded_rect(source: &Source) -> bool {
    let Geometry::RoundedRect { .. } = source.shape else {
        return false;
    };
    let fill_ok = match &source.fill {
        None | Some(Brush::Solid(_)) => true,
        Some(Brush::Linear { stops, .. }) => {
            stops.len() == 2 && stops[0].at == 0.0 && stops[1].at == 1.0
        }
        _ => false,
    };
    let border_ok = matches!(&source.border, None | Some(Brush::Solid(_)));
    fill_ok && border_ok
}

fn dsu_find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn dsu_union(parent: &mut [usize], a: usize, b: usize) {
    let ra = dsu_find(parent, a);
    let rb = dsu_find(parent, b);
    if ra != rb {
        if ra < rb {
            parent[rb] = ra;
        } else {
            parent[ra] = rb;
        }
    }
}

/// Partition `sources` into connected components whose bounding boxes expanded
/// by `reach` overlap (so disjoint clusters farther apart than `2 * reach` can
/// be shaded in tighter independent domains).
///
/// Indices within each group are sorted in ascending input order, and groups are
/// ordered by their smallest member index.
pub fn group_welded_sources(sources: &[Source], reach: f64) -> Vec<Vec<usize>> {
    let n = sources.len();
    if n == 0 {
        return Vec::new();
    }
    let pad = if reach.is_finite() && reach > 0.0 {
        reach
    } else {
        0.0
    };
    let bounds: Vec<Option<Rect>> = sources.iter().map(|s| s.shape.bounds()).collect();

    let mut parent: Vec<usize> = (0..n).collect();

    for i in 0..n {
        let Some(a) = bounds[i] else {
            continue;
        };
        for (j, b) in bounds.iter().enumerate().skip(i + 1) {
            let Some(b) = *b else {
                continue;
            };
            let overlaps = a.x0 - pad <= b.x1 + pad
                && b.x0 - pad <= a.x1 + pad
                && a.y0 - pad <= b.y1 + pad
                && b.y0 - pad <= a.y1 + pad;
            if overlaps {
                dsu_union(&mut parent, i, j);
            }
        }
    }

    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut root_to_group: Vec<Option<usize>> = vec![None; n];
    for i in 0..n {
        let r = dsu_find(&mut parent, i);
        if let Some(idx) = root_to_group[r] {
            groups[idx].push(i);
        } else {
            let idx = groups.len();
            root_to_group[r] = Some(idx);
            groups.push(vec![i]);
        }
    }
    groups
}

/// Pack the 48-byte `WeldNParams` uniform buffer for `weld_n.wgsl`.
pub fn pack_weld_n_uniforms(
    pixels: [u32; 2],
    domain: Rect,
    weld: Weld,
    source_count: usize,
    fixed_aa: f32,
) -> Result<[u8; WELD_N_UNIFORM_BYTES], Error> {
    weld.validate()?;
    if source_count == 0 || source_count > MAX_SOURCES {
        return Err(Error::Invalid("weld_n requires 1..=64 sources"));
    }
    if pixels.contains(&0)
        || !domain.width().is_finite()
        || !domain.height().is_finite()
        || domain.width() <= 0.0
        || domain.height() <= 0.0
        || !fixed_aa.is_finite()
        || fixed_aa < 0.0
    {
        return Err(Error::Invalid("weld_n viewport or AA parameter"));
    }

    let channel = |c: Channel| match c {
        Channel::Blend => 0.0_f32,
        Channel::Keep => 1.0_f32,
        Channel::Omit => 2.0_f32,
    };

    let mut out = [0u8; WELD_N_UNIFORM_BYTES];
    let mut write_vec4 = |offset: usize, v: [f32; 4]| {
        for (i, x) in v.into_iter().enumerate() {
            out[offset + i * 4..offset + i * 4 + 4].copy_from_slice(&x.to_le_bytes());
        }
    };
    write_vec4(
        0,
        [
            pixels[0] as f32,
            pixels[1] as f32,
            domain.width() as f32,
            domain.height() as f32,
        ],
    );
    write_vec4(
        16,
        [
            weld.reach as f32,
            weld.blend as f32,
            weld.progress as f32,
            source_count as f32,
        ],
    );
    write_vec4(
        32,
        [channel(weld.fill), channel(weld.border), 0.0, fixed_aa],
    );
    Ok(out)
}

/// Pack `AnalyticSource` rows into a flat `Rgba32Float` buffer (`6` texels / `24` floats per source).
pub fn pack_sources_rgba32f(sources: &[AnalyticSource], domain: Rect) -> Result<Vec<f32>, Error> {
    if sources.is_empty() || sources.len() > MAX_SOURCES {
        return Err(Error::Invalid("weld_n requires 1..=64 sources"));
    }
    let mut out = Vec::with_capacity(sources.len() * WELD_N_SOURCE_FLOATS);
    for s in sources {
        let center = s.center();
        let half = s.half();
        let rot = s.rotation();
        let grad = s.gradient();
        // col 0: geom
        out.extend_from_slice(&[
            (center[0] - domain.x0) as f32,
            (center[1] - domain.y0) as f32,
            half[0] as f32,
            half[1] as f32,
        ]);
        // col 1: params
        out.extend_from_slice(&[
            s.radius() as f32,
            s.width() as f32,
            rot[0] as f32,
            rot[1] as f32,
        ]);
        // col 2: fill0 (Oklab + alpha)
        out.extend_from_slice(&s.fill0());
        // col 3: fill1 (Oklab + alpha)
        out.extend_from_slice(&s.fill1());
        // col 4: border (Oklab + alpha)
        out.extend_from_slice(&s.border());
        // col 5: linear gradient parameters
        out.extend_from_slice(&grad.map(|v| v as f32));
    }
    Ok(out)
}

/// Convert raw [`Source`] items and pack them into `Rgba32Float` texels.
pub fn pack_raw_sources_rgba32f(sources: &[Source], domain: Rect) -> Result<Vec<f32>, Error> {
    let analytic = sources
        .iter()
        .map(AnalyticSource::from_source)
        .collect::<Result<Vec<_>, _>>()?;
    pack_sources_rgba32f(&analytic, domain)
}

/// Pack a validated [`AnalyticWeld`] (with `1..=MAX_SOURCES` sources) into a [`PackedWeldN`].
pub fn pack_analytic_weld_n(material: &AnalyticWeld) -> Result<PackedWeldN, Error> {
    let sources = material.sources();
    let domain = material.domain();
    let pixels = material.pixels();
    let uniforms = pack_weld_n_uniforms(pixels, domain, material.options(), sources.len(), 0.0)?;
    let texels_rgba32f = pack_sources_rgba32f(sources, domain)?;
    Ok(PackedWeldN {
        domain,
        pixels,
        source_count: sources.len() as u32,
        uniforms,
        texels_rgba32f,
    })
}

/// Safe little-endian byte encoding for `f32` texel buffers (`#![forbid(unsafe_code)]`).
pub fn f32_slice_to_le_bytes(floats: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(floats.len() * 4);
    for &f in floats {
        bytes.extend_from_slice(&f.to_le_bytes());
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Point;

    fn rect_source(x: f64, y: f64, w: f64, h: f64, color: Color) -> Source {
        Source {
            shape: Geometry::RoundedRect {
                bounds: Rect::new(x, y, x + w, y + h),
                radius: 8.0,
            },
            fill: Some(Brush::Solid(color)),
            border: Some(Brush::Solid(Color::srgb(0.1, 0.2, 0.3, 1.0))),
            width: 2.0,
        }
    }

    #[test]
    fn group_welded_sources_clusters_within_reach_and_separates_far_shapes() {
        let c = Color::srgb(0.8, 0.2, 0.2, 1.0);
        let sources = vec![
            rect_source(0.0, 0.0, 40.0, 40.0, c),
            rect_source(50.0, 0.0, 40.0, 40.0, c), // gap = 10 <= 2 * reach(8)
            rect_source(300.0, 0.0, 40.0, 40.0, c), // far cluster
            rect_source(350.0, 0.0, 40.0, 40.0, c), // gap = 10 <= 2 * reach(8)
        ];
        let groups = group_welded_sources(&sources, 8.0);
        assert_eq!(groups, vec![vec![0, 1], vec![2, 3]]);
    }

    #[test]
    fn group_welded_sources_chains_transitively_and_handles_empty() {
        assert!(group_welded_sources(&[], 16.0).is_empty());
        let c = Color::srgb(0.2, 0.6, 0.8, 1.0);
        let sources = vec![
            rect_source(0.0, 0.0, 20.0, 20.0, c),
            rect_source(30.0, 0.0, 20.0, 20.0, c),
            rect_source(60.0, 0.0, 20.0, 20.0, c),
            rect_source(90.0, 0.0, 20.0, 20.0, c),
        ];
        assert_eq!(group_welded_sources(&sources, 6.0), vec![vec![0, 1, 2, 3]]);
    }

    #[test]
    fn oklab_conversion_handles_white_black_and_alpha() {
        let white = linear_rgba_to_oklab(Color([1.0, 1.0, 1.0, 0.75])).unwrap();
        assert!((white[0] - 1.0).abs() < 1e-4);
        assert!(white[1].abs() < 1e-4);
        assert!(white[2].abs() < 1e-4);
        assert!((white[3] - 0.75).abs() < 1e-6);

        let black = linear_rgba_to_oklab(Color([0.0, 0.0, 0.0, 1.0])).unwrap();
        assert_eq!(black, [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn pack_weld_n_uniforms_layout_is_48_bytes() {
        let domain = Rect::new(10.0, 20.0, 210.0, 120.0);
        let weld = Weld::all()
            .reach(12.0)
            .blend(24.0)
            .morph(0.5)
            .fill(Channel::Blend)
            .border(Channel::Keep);
        let bytes = pack_weld_n_uniforms([400, 200], domain, weld, 6, 0.0).unwrap();
        assert_eq!(bytes.len(), WELD_N_UNIFORM_BYTES);

        let lane = |i: usize| f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(
            [lane(0), lane(1), lane(2), lane(3)],
            [400.0, 200.0, 200.0, 100.0]
        );
        assert_eq!([lane(4), lane(5), lane(6), lane(7)], [12.0, 24.0, 0.5, 6.0]);
        assert_eq!([lane(8), lane(9), lane(10), lane(11)], [0.0, 1.0, 0.0, 0.0]);
    }

    #[test]
    fn pack_sources_rgba32f_packs_six_texels_per_source_for_more_than_three_shapes() {
        let sources: Vec<Source> = (0..8)
            .map(|i| {
                rect_source(
                    f64::from(i) * 30.0,
                    10.0,
                    24.0,
                    24.0,
                    Color::srgb(0.1 * f64::from(i), 0.4, 0.8, 1.0),
                )
            })
            .collect();
        let weld = Weld::all().reach(10.0);
        let material = AnalyticWeld::from_sources_n(&sources, weld, 2.0).unwrap();
        let packed = pack_analytic_weld_n(&material).unwrap();

        assert_eq!(packed.source_count, 8);
        assert_eq!(packed.texels_rgba32f.len(), 8 * WELD_N_SOURCE_FLOATS);
        assert_eq!(packed.texel_bytes().len(), 8 * WELD_N_SOURCE_BYTES);

        // First source center is offset by domain origin.
        let expected_cx = (12.0 - packed.domain.x0) as f32;
        let expected_cy = (22.0 - packed.domain.y0) as f32;
        assert!((packed.texels_rgba32f[0] - expected_cx).abs() < 1e-4);
        assert!((packed.texels_rgba32f[1] - expected_cy).abs() < 1e-4);
        assert_eq!(packed.texels_rgba32f[2], 12.0);
        assert_eq!(packed.texels_rgba32f[3], 12.0);
        assert_eq!(packed.texels_rgba32f[4], 8.0);
        assert_eq!(packed.texels_rgba32f[5], 2.0);
        assert_eq!(packed.texels_rgba32f[6], 1.0);
        assert_eq!(packed.texels_rgba32f[7], 0.0);
    }

    #[test]
    fn is_axis_aligned_rounded_rect_rejects_contours() {
        let rect = rect_source(0.0, 0.0, 20.0, 20.0, Color::srgb(1.0, 0.0, 0.0, 1.0));
        assert!(is_axis_aligned_rounded_rect(&rect));

        let contour = Source {
            shape: Geometry::Contours(vec![vec![
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Point::new(10.0, 10.0),
            ]]),
            fill: Some(Brush::Solid(Color::srgb(1.0, 0.0, 0.0, 1.0))),
            border: None,
            width: 0.0,
        };
        assert!(!is_axis_aligned_rounded_rect(&contour));
    }
}
