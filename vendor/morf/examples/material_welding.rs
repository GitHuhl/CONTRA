//! Run `cargo run -p morf --example material_welding`. This resolves the real
//! scene pipeline and checks cache reuse. It intentionally opens no window.
use morf::prelude::*;

fn panel(progress: f64) -> El {
    let a = col![text("Oscillator")]
        .pad(L)
        .size(130., 80.)
        .fill(Gradient::vertical(Role::Primary, Role::Raised))
        .stroke(Role::Ink)
        .stroke_width(2.)
        .radius(18.)
        .id("a");
    let b = col![text("Filter")]
        .pad(L)
        .size(110., 80.)
        .fill(Role::Secondary)
        .stroke(Role::Warning)
        .stroke_width(7.)
        .radius(26.)
        .id("b");
    row![a, b]
        .gap(10.)
        .melt(70.)
        .bridge(20.)
        .weld_progress(progress)
        .id("rack")
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut ui = Ui::default();
    for _ in 0..2 {
        ui.frame(panel(1.), None, Input::default(), 1. / 60.)?;
    }
    let (hits, misses, bytes) = ui.weld_cache_stats();
    assert!(hits >= 1 && misses == 1);
    println!("material welding: {hits} cache hits, {misses} bake, {bytes} retained bytes");
    Ok(())
}
