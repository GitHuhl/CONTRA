use super::*;
use morf_scene::prelude::*;

/// What the WebGL2 limits allow: 16 vertex attributes, 15 inter-stage
/// variables. The instance is sized against both.
#[test]
fn the_instance_fits_webgl2_limits() {
    let limits = morf_hal::Limits::downlevel_webgl2_defaults();
    assert!(SLOTS as u32 <= limits.max_vertex_attributes);
    assert!(SLOTS as u32 <= limits.max_inter_stage_shader_variables);
}

fn resolved(root: El) -> Vec<Painted> {
    morf_scene::resolve(&SceneSpec::new(root).offered(Size::new(320., 200.)))
        .expect("resolves")
        .paint
}

#[test]
fn a_card_with_shadows_strokes_and_a_gradient_is_fully_covered() {
    let paint = resolved(
        stack![
            block(120., 60.)
                .radius(12.)
                .fill(Gradient::linear(
                    90.,
                    [(0., Color::srgb(1., 0., 0.)), (1., Color::srgb(0., 0., 1.))]
                ))
                .stroke(Color::srgb(0., 0., 0.))
                .stroke_width(2.)
                .shadow(Shadow::soft(8.))
                .shadow(Shadow::inset(4.))
                .at(20., 20.),
            stack![block(200., 40.).fill(Color::srgb(0., 1., 0.))]
                .size(100., 80.)
                .radius(16.)
                .clip()
                .at(160., 40.),
        ]
        .size(320., 200.)
        .radius(0.)
        .fill(Color::srgb(0.1, 0.1, 0.1)),
    );
    let coverage = classify(&paint);
    assert!(coverage.complete(), "{coverage:?}");
    assert_eq!(coverage.supported, paint.len());
}

#[test]
fn what_the_pass_cannot_draw_is_counted_by_reason() {
    let star = |s: Size| {
        Path::default()
            .move_to(Point::new(s.width / 2., 0.))
            .line_to(Point::new(s.width, s.height))
            .line_to(Point::new(0., s.height))
            .close()
    };
    let paint = resolved(
        stack![
            block(60., 60.).outline(star).fill(Color::srgb(1., 0., 0.)),
            // A rounded clip inside a rounded clip inside a rounded clip:
            // two nest (the second as a path), the third does not.
            stack![
                stack![
                    stack![block(30., 30.).fill(Color::srgb(0., 1., 0.))]
                        .size(40., 40.)
                        .radius(8.)
                        .clip()
                ]
                .size(50., 50.)
                .radius(10.)
                .clip()
            ]
            .size(80., 80.)
            .radius(12.)
            .clip()
            .at(100., 20.),
            block(60., 30.)
                .fill(Gradient::linear(
                    0.,
                    (0..6).map(|i| (i as f32 / 5., Color::srgb(i as f32 / 5., 0., 0.)))
                ))
                .at(200., 20.),
        ]
        .size(320., 200.),
    );
    let mut paint = paint;
    // The star draws; the same entry with a path the geometry kernel
    // refuses (a line with no start) does not.
    let star = paint
        .iter()
        .position(|p| p.rect.is_none() && p.layer == morf_scene::Layer::Fill)
        .expect("the star");
    assert_eq!(classify(&paint[star..=star]).supported, 1);
    paint.push(paint[star].clone());
    paint.last_mut().expect("pushed").path = std::sync::Arc::new(morf_geometry::Path {
        commands: vec![morf_geometry::PathCommand::LineTo(Point::new(1., 1.))],
    });
    let coverage = classify(&paint);
    assert_eq!(coverage.unsupported(Reason::Path), 1, "{coverage:?}");
    assert_eq!(coverage.unsupported(Reason::ClipDepth), 1, "{coverage:?}");
    let refused: usize = coverage.unsupported.iter().sum();
    assert_eq!(coverage.supported + refused, paint.len());
}

#[test]
fn the_lookup_table_is_sized_as_vello_common_sizes_it() {
    let c = Color::srgb(0., 0., 0.);
    let size = |offsets: &[f32]| {
        super::ramp::lut_size(&offsets.iter().map(|&t| (t, c)).collect::<Vec<_>>())
    };
    assert_eq!(size(&[0., 1.]), 256);
    assert_eq!(size(&[0., 0.5, 1.]), 512);
    // Padded out to 0 and 1: three ranges.
    assert_eq!(size(&[0.2, 0.8]), 1024);
    assert_eq!(size(&[0.1, 1.]), 512);
    assert_eq!(size(&[0., 0.001, 1.]), 1024);
    assert_eq!(size(&[0., 0.0001, 1.]), 4096);
    // A hard stop: a zero-width range.
    assert_eq!(size(&[0., 0.5, 0.5, 1.]), 4096);
}

#[test]
fn a_steady_frame_reuses_its_buffers() {
    let paint = resolved(
        stack![
            block(40., 30.)
                .radius(6.)
                .fill(Color::srgb(1., 0., 0.))
                .shadow(Shadow::soft(4.))
        ]
        .size(100., 80.)
        .radius(8.)
        .clip(),
    );
    let mut cpu = Instances::new(1024, 4);
    let build = |cpu: &mut Instances| {
        cpu.begin(paint.len());
        let count = cpu.build(&paint, Affine::IDENTITY, &|_, _| true, None);
        cpu.encode();
        count
    };
    let first = build(&mut cpu).expect("supported");
    let (at, capacity) = (cpu.bytes.as_ptr(), cpu.bytes.capacity());
    let list = (cpu.list.as_ptr(), cpu.list.capacity());
    let clips = cpu.walk.clip_capacity();
    for _ in 0..3 {
        assert_eq!(build(&mut cpu), Ok(first));
        assert_eq!((cpu.bytes.as_ptr(), cpu.bytes.capacity()), (at, capacity));
        assert_eq!((cpu.list.as_ptr(), cpu.list.capacity()), list);
        assert_eq!(cpu.walk.clip_capacity(), clips);
    }
    assert_eq!(cpu.bytes.len(), first * SLOTS * 16);
}

/// Every instance's quad lies inside its device box, which damage relies
/// on: the box of each corner the vertex shader can place.
#[test]
fn an_instance_box_holds_its_quad() {
    let mut one = build::clear([10, 10]);
    // Rotated, scaled, stroked.
    let (s, c) = 0.7_f32.sin_cos();
    one[0] = [2. * c, 2. * s, -1.5 * s, 1.5 * c];
    one[1] = [40., 30., 0., 0.];
    one[2] = [-5., -3., 12., 9.];
    one[3] = [build::code(1., 0.), 0., 2., 4.];
    let b = build::device_box(&one);
    let [a, bb, cc, d] = one[0];
    let det = a * d - bb * cc;
    let e = 0.5 * (a * a + bb * bb + cc * cc + d * d);
    let grow = (e + (e * e - det * det).max(0.).sqrt()).sqrt() / det.abs() + 2.;
    for (x, y) in [
        (-5. - grow, -3. - grow),
        (12. + grow, -3. - grow),
        (-5. - grow, 9. + grow),
        (12. + grow, 9. + grow),
    ] {
        let (px, py) = (a * x + cc * y + 40., bb * x + d * y + 30.);
        assert!(
            b[0] < px && px < b[2] && b[1] < py && py < b[3],
            "{px},{py} outside {b:?}"
        );
    }
}

/// Text the atlas cannot hold at the right size or angle is drawn from its
/// outlines, so a run at any angle or size classifies as drawable.
#[test]
fn text_under_rotation_or_past_the_atlas_size_is_drawn() {
    let mut spec = SceneSpec::new(
        stack![
            text("upright").text_size(14.),
            text("turned").text_size(14.).rotation(0.3).at(0., 40.),
            text("huge").text_size(300.).at(0., 80.),
        ]
        .size(320., 200.),
    )
    .offered(Size::new(320., 200.));
    spec.font = Some(morf_scene::Font::new(epaint_default_fonts::HACK_REGULAR).unwrap());
    let paint = morf_scene::resolve(&spec).expect("resolves").paint;
    let coverage = classify(&paint);
    assert!(coverage.complete(), "{coverage:?}");
}

/// A scene with more than `patch::PASS_LIMIT` (64) refused spans inside a
/// clipped container patches every span cleanly and splits into sequential
/// GPU render passes without returning `Error::Unsupported`.
#[test]
fn more_than_64_patched_spans_succeed_across_passes() {
    use crate::kurbo::{Rect, Shape as _};
    use morf_scene::{Vector, VectorCommand};
    use std::sync::Arc;

    let count = patch::PASS_LIMIT + 8;
    let size = [320, 200];
    let children: Vec<El> = (0..count)
        .map(|i| {
            let x = f64::from((i % 12) as u32 * 22 + 8);
            let y = f64::from((i / 12) as u32 * 22 + 8);
            let vector = Arc::new(
                Vector::new(
                    12.,
                    12.,
                    vec![VectorCommand::Fill {
                        path: Rect::new(0., 0., 12., 12.).to_path(0.01),
                        transform: Affine::IDENTITY,
                        brush: crate::peniko::Brush::Solid(crate::peniko::Color::from_rgba8(
                            ((i * 7) % 256) as u8,
                            180,
                            ((i * 13) % 256) as u8,
                            255,
                        )),
                        brush_transform: Affine::IDENTITY,
                        rule: crate::peniko::Fill::NonZero,
                    }],
                )
                .expect("vector"),
            );
            block(12., 12.)
                .fill(Fill::Vector(vector, Fit::Fill))
                .at(x, y)
        })
        .collect();
    let paint = resolved(stack(children).size(320., 200.).radius(8.).clip());
    assert_eq!(classify(&paint).unsupported(Reason::Vector), count);

    let mut patches = patch::Patches::default();
    let mut cpu = Instances::new(1024, 4);
    cpu.walk.size = size;
    let mut list = patches.begin(&paint, Affine::IDENTITY, size);
    loop {
        cpu.begin(list.len());
        match cpu.build(&list, Affine::IDENTITY, &|_, _| true, None) {
            Ok(_) => break,
            Err(Error::Unsupported { index, reason }) => {
                assert!(
                    patches.patch(&mut list, index, reason, Affine::IDENTITY, size),
                    "entry {index} ({reason}) must patch cleanly past 64 spans"
                );
            }
            Err(other) => panic!("unexpected error: {other}"),
        }
    }
    patches.end();

    assert_eq!(patches.count(), count);
    assert_eq!(list.len(), paint.len());
    let batches = patch::pass_ranges(&cpu.layers.runs, 0, patch::PASS_LIMIT, |bind| match bind {
        layer::Bind::Image(image) if patches.is_patch(&image.rgba) => {
            Some(image.rgba.as_ptr() as usize)
        }
        _ => None,
    });
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].start, 0);
    assert_eq!(batches[0].end, batches[1].start);
    assert_eq!(batches[1].end, cpu.layers.runs.len());
}
