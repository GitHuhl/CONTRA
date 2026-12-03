use super::*;

/// A lead `lead` wide, then a memoised panel of two buttons, counting
/// its builds.
fn memo_tree(ui: &mut Ui, deps: u64, lead: f64, built: &mut usize) -> El {
    let panel = ui.memo("panel", deps, |_| {
        *built += 1;
        col([
            block(40., 40.)
                .fill(Role::Raised)
                .a11y(A11y::Button)
                .id("m.a"),
            block(40., 40.)
                .fill(Role::Raised)
                .a11y(A11y::Button)
                .id("m.b"),
        ])
        .id("m")
    });
    row([block(lead, 10.).fill(Role::Surface), panel]).align(Align::Start)
}
/// The same tree built plainly, for what a memo must paint like.
fn plain_tree(lead: f64) -> El {
    let mut t = memo_tree(&mut Ui::default(), 0, lead, &mut 0);
    t.children_mut()[1].payload_mut().extras_mut().memo = None;
    t
}
const ROOM: Option<Size> = Some(Size::new(300., 200.));

#[test]
fn a_ui_with_kept_memos_stays_send() {
    fn send<T: Send>() {}
    send::<Ui>();
}

#[test]
fn a_memo_builds_once_while_its_deps_hold_and_again_when_they_change() {
    let mut ui = Ui::default();
    let mut built = 0;
    for _ in 0..4 {
        let t = memo_tree(&mut ui, 1, 50., &mut built);
        ui.frame(t, ROOM, PointerInput::default(), 0.016).unwrap();
    }
    assert_eq!(built, 1);
    let t = memo_tree(&mut ui, 2, 50., &mut built);
    ui.frame(t, ROOM, PointerInput::default(), 0.016).unwrap();
    assert_eq!(built, 2, "new deps build it again");
    let t = memo_tree(&mut ui, 2, 50., &mut built);
    let f = ui.frame(t, ROOM, PointerInput::default(), 0.016).unwrap();
    assert_eq!(built, 2);
    assert!(
        f.scene.surface("m.b").is_some(),
        "the kept subtree is in the scene"
    );
}

/// Hover warms a button inside a memo on the same frames it would outside
/// one, and the memo rests again once the spring does.
#[test]
fn a_hovered_button_in_a_memo_is_restyled() {
    let (mut ui, mut plain) = (Ui::default(), Ui::default());
    let mut built = 0;
    let step = |ui: &mut Ui, plain: &mut Ui, p: PointerInput, built: &mut usize| {
        ui.anticipate(p.pos);
        let t = memo_tree(ui, 1, 50., built);
        let a = paint_color(&ui.frame(t, ROOM, p, 0.016).unwrap(), "m.a");
        let b = paint_color(
            &plain.frame(plain_tree(50.), ROOM, p, 0.016).unwrap(),
            "m.a",
        );
        (a, b)
    };
    let rest = step(&mut ui, &mut plain, PointerInput::default(), &mut built).0;
    step(&mut ui, &mut plain, PointerInput::default(), &mut built);
    // Told the pointer before the build, the memo warms on the frame the
    // hover lands, as a plain tree does.
    for _ in 0..60 {
        let (a, b) = step(&mut ui, &mut plain, at(70., 20., false), &mut built);
        assert_eq!(a, b, "the memo paints what a plain tree does");
    }
    let hot = step(&mut ui, &mut plain, at(70., 20., false), &mut built).0;
    assert_ne!(hot, rest, "hover warmed the fill");
    let settled = built;
    step(&mut ui, &mut plain, at(70., 20., false), &mut built);
    assert_eq!(built, settled, "a settled hover builds nothing");
    step(&mut ui, &mut plain, at(250., 150., false), &mut built);
    for _ in 0..60 {
        step(&mut ui, &mut plain, at(250., 150., false), &mut built);
    }
    assert_eq!(
        step(&mut ui, &mut plain, at(250., 150., false), &mut built).0,
        rest
    );
}

/// Pushed along by what precedes it, a kept memo is not built again, and
/// it paints and is hit where it now stands.
#[test]
fn a_moved_memo_paints_and_hits_where_it_went() {
    let mut ui = Ui::default();
    let mut built = 0;
    for _ in 0..2 {
        let t = memo_tree(&mut ui, 1, 50., &mut built);
        ui.frame(t, ROOM, PointerInput::default(), 0.016).unwrap();
    }
    let snapshot = ui.scene_snapshot().unwrap();
    let previous_paint = snapshot.paint.clone();
    let t = memo_tree(&mut ui, 1, 90., &mut built);
    let f = ui.frame(t, ROOM, PointerInput::default(), 0.016).unwrap();
    assert_eq!(built, 1);
    let walked =
        morf_scene::resolve(&SceneSpec::new(plain_tree(90.)).offered(Size::new(300., 200.)))
            .unwrap();
    assert_eq!(f.scene.paint, walked.paint);
    assert_eq!(f.scene.surface("m.b").unwrap().frame.x, 90.);
    assert_eq!(snapshot.surface("m.b").unwrap().frame.x, 50.);
    assert_eq!(snapshot.paint, previous_paint);
    let t = memo_tree(&mut ui, 1, 90., &mut built);
    ui.frame(t, ROOM, at(110., 60., false), 0.016).unwrap();
    assert!(
        ui.get("m.b").hovered,
        "the moved button is hit where it stands"
    );
}

/// An outer memo built again keeps the inner one it nests; the inner
/// one's hover rebuilds both, since the outer one holds it.
#[test]
fn nested_memos_rebuild_only_what_changed() {
    let mut ui = Ui::default();
    let frame = |ui: &mut Ui, deps: u64, p: PointerInput, n: &mut (usize, usize)| {
        let t = ui.memo("outer", deps, |ui| {
            n.0 += 1;
            let kid = ui.memo("inner", 0, |_| {
                n.1 += 1;
                block(40., 40.)
                    .fill(Role::Raised)
                    .a11y(A11y::Button)
                    .id("in.b")
            });
            col([block(40., 40.).fill(Role::Raised).id("out.a"), kid])
        });
        ui.frame(row([t]), ROOM, p, 0.016)
            .unwrap()
            .scene
            .paint
            .len()
    };
    let mut n = (0, 0);
    let full = frame(&mut ui, 1, PointerInput::default(), &mut n);
    assert_eq!(frame(&mut ui, 1, PointerInput::default(), &mut n), full);
    assert_eq!(n, (1, 1));
    assert_eq!(frame(&mut ui, 2, PointerInput::default(), &mut n), full);
    assert_eq!(
        n,
        (2, 1),
        "the outer memo rebuilt around the kept inner one"
    );
    assert_eq!(frame(&mut ui, 2, PointerInput::default(), &mut n), full);
    frame(&mut ui, 2, at(20., 60., false), &mut n);
    frame(&mut ui, 2, at(20., 60., false), &mut n);
    assert!(n.0 > 2 && n.1 > 1, "the inner hover built both again");
    assert!(ui.get("in.b").hovered);
}

/// A canvas's label shapes once: the same (font, size, text) hands back the
/// same run, and another size is its own.
#[test]
fn a_text_run_is_shaped_once_and_kept() {
    let font = Font::new(epaint_default_fonts::HACK_REGULAR).unwrap();
    let mut ui = Ui::default();
    let a = ui.text_run(&font, "gain", 12.).unwrap();
    let b = ui.text_run(&font, "gain", 12.).unwrap();
    assert!(Arc::ptr_eq(&a, &b), "the run was shaped again");
    let big = ui.text_run(&font, "gain", 24.).unwrap();
    assert!(big.advance > a.advance);
}

/// The cache keys on and shapes with the variation axes: an app that pins Martian
/// Mono's `wdth` below its default, and a cache that ignored it came out wide.
#[test]
fn text_runs_honour_axes() {
    let inter = Font::new(ttf_inter::REGULAR).unwrap();
    let runs = Ui::default().text_runs();
    let regular = runs.get(&inter, "SYNTH", 24., &[("wght", 400.)]).unwrap();
    let bold = runs.get(&inter, "SYNTH", 24., &[("wght", 700.)]).unwrap();
    assert!(bold.advance > regular.advance, "the wght axis was ignored");
    let again = runs.get(&inter, "SYNTH", 24., &[("wght", 400.)]).unwrap();
    assert!(Arc::ptr_eq(&regular, &again));
}

/// The path's baseline is y = 0 and its ink stays within ascent above and
/// descent below, so `.at(y + ascent)` places the top-left at y.
#[test]
fn text_run_baseline_is_ascent_below_the_top() {
    let font = Font::new(epaint_default_fonts::HACK_REGULAR).unwrap();
    let run = Ui::default()
        .text_runs()
        .get(&font, "Hg", 96., &[])
        .unwrap();
    let points = run.path.flatten(0.1, 250_000).unwrap().concat();
    let b = morf_geometry::bounds(points).unwrap();
    assert!(b.y0 < -0.5 * run.ascent && b.y0 >= -run.ascent, "{b:?}");
    assert!(b.y1 > 0. && b.y1 <= run.descent, "{b:?}");
}

/// A handle cloned into a canvas closure on another thread shares the cache,
/// and the cache stays bounded however many labels go through it.
#[test]
fn text_runs_handle_is_shared_and_bounded() {
    let font = Font::new(epaint_default_fonts::HACK_REGULAR).unwrap();
    let mut ui = Ui::default();
    let runs = ui.text_runs();
    let f = font.clone();
    let there = std::thread::spawn(move || runs.get(&f, "gain", 12., &[]).unwrap())
        .join()
        .unwrap();
    assert!(Arc::ptr_eq(
        &there,
        &ui.text_run(&font, "gain", 12.).unwrap()
    ));
    let runs = ui.text_runs();
    for i in 0..5000 {
        runs.get(&font, &i.to_string(), 12., &[]).unwrap();
        assert!(runs.len() <= 2048);
    }
}

#[test]
fn retained_layout_floats_reposition_and_rebuild_only_for_dependencies() {
    let mut ui = Ui::default();
    let mut built = 0;
    for width in [100., 100., 180., 180.] {
        let root = ui.memo_with_layout_floats("root", 0, |_| {
            built += 1;
            stack([block(12., 10.)
                .id("float")
                .float()
                .anchor(Align::End, Align::End)])
        });
        let scene = ui
            .frame(
                root,
                Some(Size::new(width, 80.)),
                PointerInput::default(),
                0.,
            )
            .unwrap()
            .scene;
        assert_eq!(scene.surface("float").unwrap().frame.x, width - 12.);
        assert_eq!(scene.surface("float").unwrap().frame.y, 70.);
    }
    assert_eq!(
        built, 1,
        "layout floats keep their owned declaration but still resolve new offers"
    );
    let root = ui.memo_with_layout_floats("root", 1, |_| {
        built += 1;
        stack([block(16., 10.)
            .id("float")
            .float()
            .anchor(Align::End, Align::End)])
    });
    let scene = ui
        .frame(
            root,
            Some(Size::new(180., 80.)),
            PointerInput::default(),
            0.,
        )
        .unwrap()
        .scene;
    assert_eq!(scene.surface("float").unwrap().frame.x, 164.);
    assert_eq!(built, 2);
}

#[test]
fn settled_root_memo_reuses_scene_but_configuration_and_input_resolve_again() {
    use std::sync::Arc;
    let mut ui = Ui::default();
    let build = |ui: &mut Ui| {
        ui.memo_with_layout_floats("root", 0, |_| {
            stack([block(12., 10.)
                .id("float")
                .float()
                .anchor(Align::End, Align::End)])
        })
    };
    let root = build(&mut ui);
    ui.frame(
        root,
        Some(Size::new(100., 80.)),
        PointerInput::default(),
        0.,
    )
    .unwrap();
    let first = ui.scene_snapshot().unwrap();
    for _ in 0..4 {
        let root = build(&mut ui);
        let frame = ui
            .frame(
                root,
                Some(Size::new(100., 80.)),
                PointerInput::default(),
                0.016,
            )
            .unwrap();
        assert!(!frame.animating);
        assert!(frame.edits.is_empty());
        assert!(Arc::ptr_eq(&first, &ui.scene_snapshot().unwrap()));
        assert_eq!(ui.layout_stats().validated_nodes, 0);
    }
    ui.set_scale(Some(2.));
    let root = build(&mut ui);
    ui.frame(
        root,
        Some(Size::new(100., 80.)),
        PointerInput::default(),
        0.016,
    )
    .unwrap();
    let scaled = ui.scene_snapshot().unwrap();
    assert!(!Arc::ptr_eq(&first, &scaled));
    let root = build(&mut ui);
    ui.frame(
        root,
        Some(Size::new(140., 80.)),
        PointerInput::default(),
        0.016,
    )
    .unwrap();
    let resized = ui.scene_snapshot().unwrap();
    assert!(!Arc::ptr_eq(&scaled, &resized));
    assert_eq!(resized.surface("float").unwrap().frame.x, 128.);
    let root = build(&mut ui);
    ui.frame(
        root,
        Some(Size::new(140., 80.)),
        PointerInput {
            pos: Some(Point::new(134., 75.)),
            ..Default::default()
        },
        0.016,
    )
    .unwrap();
    assert!(!Arc::ptr_eq(&resized, &ui.scene_snapshot().unwrap()));
    ui.set_layout_limits(morf_layout::Limits {
        nodes: 1,
        ..Default::default()
    })
    .unwrap();
    let root = build(&mut ui);
    assert!(
        ui.frame(
            root,
            Some(Size::new(140., 80.)),
            PointerInput::default(),
            0.016
        )
        .is_err()
    );
}

/// What a caller declares on a reused memo's root lands on the kept
/// subtree: a padding changed after reuse moves the children without a
/// rebuild, and an unchanged one keeps the subtree reused.
#[test]
fn a_reused_memo_root_takes_the_callers_declaration() {
    let mut ui = Ui::default();
    let mut built = 0;
    let frame = |ui: &mut Ui, pad: f64, built: &mut usize| {
        let t = memo_tree(ui, 1, 50., built);
        let mut t = t;
        let panel = &mut t.children_mut()[1];
        *panel = std::mem::replace(panel, block(0., 0.)).pad(pad);
        let f = ui.frame(t, ROOM, PointerInput::default(), 0.016).unwrap();
        let x = f.scene.surface("m.a").unwrap().frame.x;
        let reused = f.scene.memos_at("m.a").any(|(_, reused)| reused);
        (x, reused)
    };
    let (x0, _) = frame(&mut ui, 0., &mut built);
    let (x1, reused) = frame(&mut ui, 0., &mut built);
    assert_eq!((x1, built), (x0, 1));
    assert!(reused, "an unchanged root keeps the subtree reused");
    let (x2, _) = frame(&mut ui, 20., &mut built);
    assert_eq!(built, 1, "a root declaration is not a rebuild");
    assert_eq!(x2, x0 + 20., "the caller's padding reached the kept root");
    let (x3, reused) = frame(&mut ui, 20., &mut built);
    assert_eq!((x3, built), (x2, 1));
    assert!(reused, "declared the same again, it is reused again");
    let (x4, _) = frame(&mut ui, 0., &mut built);
    assert_eq!((x4, built), (x0, 1), "and back");
}

/// A kept subtree is laid out again in the room it is offered: wrapping
/// text in a memo follows a resize as the same text built plainly does.
#[test]
fn a_kept_memo_follows_a_resize() {
    let words = || col([text("one two three four five six seven eight nine ten").id("t")]);
    let size = |ui: &mut Ui, el: El, w: f64| {
        let f = ui
            .frame(
                col([el]),
                Some(Size::new(w, 400.)),
                PointerInput::default(),
                0.016,
            )
            .unwrap();
        f.scene.surface("t").unwrap().frame.size
    };
    let mut ui = Ui::default();
    for w in [600., 600., 80.] {
        let m = ui.memo("m", 1, |_| words());
        let kept = size(&mut ui, m, w);
        let plain = size(&mut Ui::default(), words(), w);
        assert_eq!(kept, plain, "at {w}");
    }
}

/// A memo left out of some frames (a tab switched away) is kept, and comes
/// back without building. A click rebuilds the memos whose build read
/// input, and leaves the ones that read none.
#[test]
fn a_hidden_memo_is_kept_and_input_rebuilds_only_its_readers() {
    let mut ui = Ui::default();
    let (mut pure, mut reader) = (0, 0);
    let tree = |ui: &mut Ui, shown: bool, pure: &mut usize, reader: &mut usize| {
        if !shown {
            return block(10., 10.);
        }
        let a = ui.memo("pure", 1, |_| {
            *pure += 1;
            block(20., 20.).id("pure.a")
        });
        let b = ui.memo("reader", 1, |ui| {
            *reader += 1;
            let lit = ui.get("reader.b").hovered;
            block(20., 20.)
                .fill(if lit { Role::Raised } else { Role::Surface })
                .id("reader.b")
        });
        row([a, b])
    };
    let press = |buttons| PointerInput {
        pos: Some(Point::new(5., 5.)),
        buttons,
        ..Default::default()
    };
    for shown in [true, false, false, true] {
        let t = tree(&mut ui, shown, &mut pure, &mut reader);
        ui.frame(t, ROOM, PointerInput::default(), 0.016).unwrap();
    }
    assert_eq!((pure, reader), (1, 1), "kept while hidden");
    for buttons in [Buttons::PRIMARY, Buttons::default(), Buttons::default()] {
        let t = tree(&mut ui, true, &mut pure, &mut reader);
        ui.frame(t, ROOM, press(buttons), 0.016).unwrap();
    }
    assert_eq!(pure, 1, "read no input: never rebuilt for it");
    assert!(reader > 1, "read input: rebuilt after the press");
}
