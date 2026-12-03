use super::*;
use crate::widgets::{button, slider, toggle};

/// What the app behind [`app`] keeps between frames.
#[derive(Clone, Default)]
struct App {
    gains: [f64; 6],
    on: [bool; 6],
    clicks: usize,
}

/// Rows of controls (one switched off for a while), a `Ui::memo` panel,
/// then a scrolled list that grows with every click.
fn app(ui: &mut Ui, s: &mut App, step: usize) -> El {
    let mut rows = Vec::new();
    for i in 0..6 {
        let go = button(ui, format!("go{i}"), "Go");
        s.clicks += usize::from(go.changed);
        let go = if i == 2 && (30..60).contains(&step) {
            go.el.disabled().into_el()
        } else {
            go.into_el()
        };
        let sw = toggle(ui, format!("on{i}"), "On", &mut s.on[i]);
        let fader = slider(ui, format!("gain{i}"), "Gain", &mut s.gains[i], 0.0..=1.0);
        let r = row([
            go,
            sw.into_el(),
            fader.into_el(),
            text(format!("{:.2}", s.gains[i])),
        ])
        .gap(4.)
        .id(format!("row{i}"));
        rows.push(r);
    }
    let items = (0..3 + s.clicks).map(|i| {
        row([
            text(format!("item {i}")),
            block(20., 10.).fill(Role::Raised),
        ])
        .pad(2.)
        .id(format!("item{i}"))
    });
    let clicks = s.clicks;
    // A memoised page inside a memoised panel, inside the shell's retained
    // subtree: what a plug-in's editor nests.
    let panel = ui.memo("panel", clicks as u64 / 2, |ui| {
        let ok = button(ui, "ok", "Ok");
        let page = ui.memo("page", clicks as u64 / 3, |_| {
            col([
                text(format!("page {}", clicks / 3)),
                block(30., 8.).fill(Role::Raised),
            ])
            .id("page")
        });
        row([ok.into_el(), page, text(format!("{clicks} clicks"))]).gap(4.)
    });
    let list = col(items.collect::<Vec<_>>())
        .size(200., 60.)
        .scroll()
        .id("list");
    // Everything under one shell, and the list two retained levels down.
    col([col([
        col(rows).gap(4.),
        row([text("panel"), panel, block(10., 10.)]).gap(4.),
        col([text("list"), list]),
    ])
    .id("shell")])
    .align(Align::Start)
}

const ROOM: Option<Size> = Some(Size::new(420., 360.));

/// Automatic retention is invisible: a `Ui` with it, driven through hover,
/// presses, drags, a growing keyed list, a disabled row, a `Ui::memo`,
/// `set_scroll`, a theme change and reduced motion,
/// paints and hit-tests exactly like one without it, frame for frame, and
/// still reuses most of the tree while the pointer rests.
#[test]
fn automatic_retention_paints_what_a_full_rebuild_does() {
    let (mut on, mut off) = (Ui::default(), Ui::default());
    off.set_auto_retain(false);
    let (mut a, mut b) = (App::default(), App::default());
    let centre = |ui: &Ui, id: &str| {
        let f = ui.scene_snapshot().unwrap().surface(id).unwrap().frame;
        (f.x + f.size.width / 2., f.y + f.size.height / 2.)
    };
    let mut reused = 0;
    for step in 0..120 {
        let target = ["go1", "on2", "gain3", "go4", "list", "ok", "go2"][step / 12 % 7];
        let input = match step % 12 {
            0..4 => PointerInput::default(),
            _ if step < 2 => PointerInput::default(),
            k => {
                let (x, y) = centre(&off, target);
                // Press on 6..8; a fader is dragged right while held.
                let held = (6..8).contains(&k);
                let drag = held && target.starts_with("gain");
                at(x + if drag { 8. * (k - 5) as f64 } else { 0. }, y, held)
            }
        };
        if step == 50 {
            on.set_scroll("list", [0., 20.]);
            off.set_scroll("list", [0., 20.]);
        }
        if step == 80 {
            let mut dark = on.theme().clone();
            dark.palette.mode = match dark.palette.mode {
                morf_scene::Mode::Dark => morf_scene::Mode::Light,
                _ => morf_scene::Mode::Dark,
            };
            on.set_theme(dark.clone());
            off.set_theme(dark);
        }
        if step == 100 {
            on.set_motion_policy(MotionPolicy::Reduced);
            off.set_motion_policy(MotionPolicy::Reduced);
        }
        let ta = app(&mut on, &mut a, step);
        let tb = app(&mut off, &mut b, step);
        let fa = on.frame(ta, ROOM, input, 0.016).unwrap();
        reused += usize::from(fa.scene.memos_at("row5").any(|(_, r)| r));
        let (pa, sa) = (
            fa.scene.paint.clone(),
            fa.scene.surfaces().cloned().collect::<Vec<_>>(),
        );
        let fb = off.frame(tb, ROOM, input, 0.016).unwrap();
        assert!(pa == fb.scene.paint, "paint differs at step {step}");
        let sb: Vec<_> = fb.scene.surfaces().cloned().collect();
        assert!(sa == sb, "surfaces differ at step {step}");
        assert!(
            fb.scene.memos_at("row5").next().is_none(),
            "off makes no memos"
        );
    }
    assert!(a.clicks > 0 && a.clicks == b.clicks, "the presses landed");
    assert!(reused > 60, "a resting row is reused: {reused} of 120");
}

/// Differential Retention-Soundness Oracle for `Ui::frame`: mutates a
/// multi-node tree through steady frames, targeted node edits, structural
/// child insertions/removals, scrolling, and keyed child reordering—resolving
/// both WITH automatic retention / live in-place span splicing and WITHOUT
/// retention (fresh from scratch)—and asserts identical `ResolvedScene` paint
/// lists, surfaces, and strictly advancing revisions.
#[test]
fn differential_retention_soundness_oracle_matches_fresh_resolve() {
    let font = Font::new(epaint_default_fonts::HACK_REGULAR).unwrap();
    let mut retained = Ui::default().font(font.clone());
    let mut fresh = Ui::default().font(font);
    fresh.set_auto_retain(false);

    let build = |step: usize| {
        let active = step % 4;
        let show_badge = step % 3 == 1;
        let reverse_cards = step == 6 || step == 7;
        let scroll_y = if step >= 4 { 14.0 } else { 0.0 };

        let mut cards = Vec::new();
        for idx in 0..4usize {
            let role = if idx == active {
                Role::Primary
            } else {
                Role::Raised
            };
            let mut body = vec![
                block(24., 14.)
                    .fill(role)
                    .radius(4.)
                    .id(format!("c{idx}.swatch")),
                text(format!(
                    "card {idx} step {}",
                    if idx == active { step } else { 0 }
                ))
                .id(format!("c{idx}.label")),
                block(16., 10.)
                    .fill(Role::Surface)
                    .id(format!("c{idx}.pad")),
            ];
            if idx == 1 && show_badge {
                body.push(
                    block(12., 12.)
                        .fill(Role::Secondary)
                        .stroke(Role::Ink)
                        .stroke_width(1.5)
                        .id("c1.badge"),
                );
            }
            cards.push(
                row(body)
                    .gap(4.)
                    .pad(4.)
                    .fill(Role::Surface)
                    .radius(6.)
                    .id(format!("card{idx}")),
            );
        }
        if reverse_cards {
            cards.reverse();
        }
        let scroller = col(cards)
            .gap(4.)
            .size(240., 90.)
            .scroll()
            .scrolled(0., scroll_y)
            .id("scroller");
        let footer = row([
            text("static-footer").id("footer.txt"),
            block(20., 10.).fill(Role::Raised).id("footer.a"),
            block(20., 10.).fill(Role::Raised).id("footer.b"),
            block(20., 10.).fill(Role::Raised).id("footer.c"),
        ])
        .gap(4.)
        .id("footer");
        col([scroller, footer])
            .gap(6.)
            .align(Align::Start)
            .id("root")
    };

    let mut last_rev = 0u64;
    let mut footer_reused = 0usize;
    for step in 0..10 {
        // Hold no `scene_snapshot` across `frame` so `retained` takes the live
        // in-place span splicing fast path (`Arc::try_unwrap`).
        let (retained_paint, retained_surfaces, rev) = {
            let f = retained
                .frame(build(step), ROOM, Input::default(), 0.016)
                .unwrap();
            footer_reused += usize::from(f.scene.memos_at("footer").any(|(_, r)| r));
            (
                f.scene.paint.clone(),
                f.scene.surfaces().cloned().collect::<Vec<_>>(),
                f.scene.revision(),
            )
        };
        assert!(
            rev > last_rev,
            "revision must advance on every resolved frame at step {step}"
        );
        last_rev = rev;

        let fresh_frame = fresh
            .frame(build(step), ROOM, Input::default(), 0.016)
            .unwrap();
        assert_eq!(
            retained_paint, fresh_frame.scene.paint,
            "paint list diverged between retained in-place splice and fresh resolve at step {step}"
        );
        let fresh_surfaces: Vec<_> = fresh_frame.scene.surfaces().cloned().collect();
        assert_eq!(
            retained_surfaces, fresh_surfaces,
            "surface list diverged between retained in-place splice and fresh resolve at step {step}"
        );
        assert!(
            fresh_frame.scene.memos_at("footer").next().is_none(),
            "fresh resolve must not create memos"
        );
    }
    assert!(
        footer_reused >= 8,
        "unchanged footer subtree should be retained across frames: {footer_reused}"
    );
}
