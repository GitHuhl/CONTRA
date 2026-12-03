//! Render a MORF scene to a PNG with no window, no egui and no tessellator.
//!
//!     cargo run -p morf-vello --example headless -- /tmp/pill.png
//!
//! The whole stack end to end: a styled tree resolves to frames, welds and
//! shells become filleted outlines, [`morf_vello::paint`] hands the z-ordered
//! paint list to Vello, and Vello antialiases it analytically. It writes a
//! file instead of opening a window only because a window is a separate
//! problem: a surface would get the same pixels.

use morf_scene::Corners;
use morf_scene::prelude::*;
use morf_vello::effects::{Budget, GpuRenderer};
use morf_vello::kurbo::Affine;
#[expect(dead_code, reason = "shared by several examples; each calls a subset")]
mod gpu_support;

const SIZE: [u32; 2] = [640, 360];

fn spec() -> SceneSpec {
    let control = |id: &str| block(28.0, 28.0).pill().fill(Role::Primary).id(id);
    let tab = col([control("plus"), control("phase"), control("warp")])
        .gap(10.0)
        .pad(22.0)
        .min_w(92.0)
        .align(Align::Center)
        .id("tab")
        .shell(12.0, Role::Raised);
    let panel = row([text("welded").text_size(22.0)])
        .size(520.0, 230.0)
        .pad(L)
        .id("panel");
    let root = col([tab, panel])
        .align(Align::Start)
        .id("root")
        .weld()
        .fill(Role::Surface);
    SceneSpec::new(root)
        .theme(Theme {
            corners: Corners {
                box_: 28.0,
                concave: 32.0,
                ..Corners::DEFAULT
            },
            ..Theme::DEFAULT
        })
        .font(Font::new(epaint_default_fonts::HACK_REGULAR).unwrap())
}

fn main() -> gpu_support::Result<()> {
    let out = std::env::args().nth(1).unwrap_or("morf-vello.png".into());
    let resolved = resolve(&spec()).expect("scene resolves");
    let rgba = pollster::block_on(rasterise(&resolved))?;
    gpu_support::save(out.as_ref(), SIZE, &rgba)?;
    println!(
        "wrote {out}: {} surfaces, {} paint ops",
        resolved.surfaces().count(),
        resolved.paint.len()
    );
    Ok(())
}

async fn rasterise(resolved: &morf_scene::ResolvedScene) -> gpu_support::Result<Vec<u8>> {
    let (_, device, queue) = gpu_support::device().await?;
    let texture = gpu_support::target(&device, SIZE);
    let format = texture.format();
    let mut renderer = GpuRenderer::new(&device, &queue, format, SIZE, Budget::default()).await?;
    let view = texture.create_view(&morf_hal::TextureViewDescriptor::default());
    renderer.render(resolved, Affine::translate((32.0, 32.0)), &view)?;
    gpu_support::readback(&device, &queue, &texture, SIZE)
}
