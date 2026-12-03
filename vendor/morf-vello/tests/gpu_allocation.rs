#![cfg(feature = "gpu-quad")]
//! First-open, changed, full-redraw and resized frames must survive GPU overflow.
use morf_scene::prelude::*;
use morf_vello::{
    effects::{Budget, GpuRenderer},
    kurbo::Affine,
};
#[expect(
    dead_code,
    reason = "shared GPU example helpers include an unused fixture"
)]
#[path = "../examples/gpu_support/mod.rs"]
mod gpu_support;
fn scene(hidden: usize, alpha: f32, color: f32) -> morf_scene::ResolvedScene {
    let root = stack((0..hidden).map(|_| {
        let mut node = block(1180., 760.).radius(0.).fill(Color::srgb(1., 0., 0.));
        for _ in 0..22 {
            node = stack([node]).size(1180., 760.).opacity(alpha);
        }
        node
    }))
    .size(1180., 760.)
    .radius(0.)
    .fill(Color::srgb(color, 0.3, 0.4));
    morf_scene::resolve(&SceneSpec::new(root)).unwrap()
}
#[test]
fn nested_layers_recover_and_present_complete_frames() {
    pollster::block_on(run()).unwrap();
}
async fn run() -> gpu_support::Result<()> {
    let (info, device, queue) = match gpu_support::device().await {
        Ok(device) => device,
        Err(error) => {
            eprintln!("SKIPPED: no GPU device ({error})");
            return Ok(());
        }
    };
    println!("ADAPTER {} {:?}", info.name, info.backend);
    for alpha in [0., 0.9] {
        let size = [1180, 760];
        let target = gpu_support::target(&device, size);
        let view = target.create_view(&morf_hal::TextureViewDescriptor::default());
        // A fresh renderer AND target prevent a stale cached frame from passing.
        let mut renderer = GpuRenderer::new(
            &device,
            &queue,
            morf_hal::TextureFormat::Rgba8Unorm,
            size,
            Budget::default(),
        )
        .await?;
        let initial = scene(1, alpha, 0.2);
        let first = renderer.render(&initial, Affine::IDENTITY, &view)?;
        assert_eq!(first.encoded_scenes, 1);
        assert_eq!(
            first.rendered_pixels,
            u64::from(size[0]) * u64::from(size[1])
        );
        let before = gpu_support::readback(&device, &queue, &target, size)?;
        assert!(
            before.as_chunks::<4>().0.iter().all(|p| p[3] == 255),
            "first frame must be opaque"
        );
        assert!(
            before
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[..3] != [0, 0, 0]),
            "first frame must contain visible color"
        );
        let next = scene(1, alpha, 0.7);
        renderer.render(&next, Affine::IDENTITY, &view)?;
        let changed = gpu_support::readback(&device, &queue, &target, size)?;
        assert_ne!(
            before, changed,
            "a failed render must not reuse the previous frame"
        );
        renderer.invalidate();
        let full = renderer.render(&next, Affine::IDENTITY, &view)?;
        assert_eq!(
            full.encoded_scenes, 1,
            "native expose must force full encoding"
        );
        assert_eq!(
            full.rendered_pixels,
            u64::from(size[0]) * u64::from(size[1])
        );
        assert_eq!(
            changed,
            gpu_support::readback(&device, &queue, &target, size)?
        );
        let resized = [590, 380];
        renderer.resize(resized)?;
        let target = gpu_support::target(&device, resized);
        let resized_view = target.create_view(&morf_hal::TextureViewDescriptor::default());
        let frame = renderer.render(&next, Affine::scale(0.5), &resized_view)?;
        assert_eq!(frame.encoded_scenes, 1);
        assert_eq!(
            frame.rendered_pixels,
            u64::from(resized[0]) * u64::from(resized[1])
        );
        let pixels = gpu_support::readback(&device, &queue, &target, resized)?;
        assert!(
            pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255),
            "resized first frame must be opaque"
        );
        println!(
            "PASS alpha={alpha} first_opaque={} changed=true full_redraw=true resized_opaque={}",
            size[0] * size[1],
            resized[0] * resized[1]
        );
    }
    Ok(())
}
