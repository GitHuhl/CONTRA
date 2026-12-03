//! The three claims that hold every control together: a variant is arithmetic
//! on one role, one theme unit steps every size, and a readout says what it
//! was given.
use morf::prelude::*;

fn face(v: Variant) -> Style {
    let mut ui = Ui::default();
    button(&mut ui, "b", "Save")
        .el
        .variant(v)
        .el()
        .payload()
        .style
        .clone()
}

#[test]
fn a_stretched_button_centres_its_intrinsic_label_on_both_axes() {
    for size in [Size::new(180., 60.), Size::new(240., 80.)] {
        let mut ui = Ui::default();
        let mut el = button(&mut ui, "button", "Appearance").el.size(S).el();
        el.children_mut()[0] = el.children()[0].clone().text_size(22.).id("label");
        let scene = resolve(
            &SceneSpec::new(el.size(size.width, size.height))
                .font(Font::new(epaint_default_fonts::HACK_REGULAR).unwrap()),
        )
        .unwrap();
        let face = scene.surface("button").unwrap().frame;
        let label = scene.surface("label").unwrap().frame;
        assert!((face.center().0 - label.center().0).abs() < 0.01);
        assert!((face.center().1 - label.center().1).abs() < 0.01);
        assert!(label.x >= face.x && label.right() <= face.right());
        assert!(label.y >= face.y && label.bottom() <= face.bottom());
    }
}

/// Each variant is arithmetic on one role: filled, faded, stroked, bare.
#[test]
fn a_variant_paints_the_role_without_naming_a_second_colour() {
    assert_eq!(face(Variant::Solid).fill, Some(Fill::Role(Role::Primary)));
    assert_eq!(
        face(Variant::Soft).fill,
        Some(Fill::Faded(Role::Primary, 0.18))
    );
    let outline = face(Variant::Outline);
    assert_eq!(outline.fill, None);
    assert_eq!(
        outline.stroke.and_then(|s| s.fill),
        Some(Fill::Role(Role::Primary))
    );
    assert_eq!(face(Variant::Ghost).fill, None);
    // A filled face carries contrast ink; the rest speak as the role.
    let ink = |v: Variant| {
        let mut ui = Ui::default();
        let el = button(&mut ui, "b", "Save").el.variant(v).el();
        el.children()[0].payload().style.fill.clone()
    };
    assert_eq!(ink(Variant::Solid), Some(Fill::Role(Role::Ink)));
    assert_eq!(ink(Variant::Ghost), Some(Fill::Role(Role::Primary)));
}

/// One `Theme.control` unit, five steps, and pixels as the escape hatch.
#[test]
fn the_size_scale_steps_every_control_off_the_theme_unit() {
    let width = |c: Control| {
        let scene = resolve(&SceneSpec::new(c.el())).expect("resolves");
        scene.surface("sw").expect("the toggle").frame.size.width
    };
    let mut ui = Ui::default();
    let mut sw = |size: SpacingToken| {
        let mut on = false;
        toggle(&mut ui, "sw", "Switch", &mut on).el.size(size)
    };
    let (xs, m, xl) = (width(sw(Xs)), width(sw(M)), width(sw(Xl)));
    assert!(xs < m && m < xl, "{xs} {m} {xl}");
    // M is ten units of the default 4 px control step.
    assert!((m - 40.).abs() < 0.01, "{m}");
    // Steps are even: Xs and Xl sit two units either side of M.
    assert!(((xl - m) - (m - xs)).abs() < 0.01);
    assert!((width(sw(M).px(64.)) - 64.).abs() < 0.01);
}

/// The glyph runs a control resolves to, in paint order.
fn runs(c: Control) -> Vec<usize> {
    let spec = SceneSpec::new(c.el()).font(Font::new(epaint_default_fonts::HACK_REGULAR).unwrap());
    resolve(&spec)
        .expect("resolves")
        .paint
        .iter()
        .filter_map(|p| p.text.as_ref().map(|t| t.glyphs.len()))
        .collect()
}

/// A readout prints the units the parameter has, and two decimals when the
/// caller says nothing.
#[test]
fn a_control_prints_the_value_text_it_is_given() {
    let mut ui = Ui::default();
    let mut hz = 440.0;
    let bare = runs(slider(&mut ui, "cut", "Cutoff", &mut hz, 20.0..=20_000.0).el);
    // Label, then readout: the default is `{value:.2}`, so "440.00".
    assert_eq!(bare, vec!["Cutoff".len(), "440.00".len()], "{bare:?}");
    let with = runs(
        slider(&mut ui, "cut", "Cutoff", &mut hz, 20.0..=20_000.0)
            .el
            .value_text("440 Hz"),
    );
    assert_eq!(with, vec!["Cutoff".len(), "440 Hz".len()], "{with:?}");
    // A knob keeps the reading inside its arc and the name below it.
    let dial = runs(
        knob(&mut ui, "cut", "Cutoff", &mut hz, 20.0..=20_000.0)
            .el
            .value_text("440 Hz"),
    );
    assert_eq!(
        dial,
        vec!["440".len(), "Hz".len(), "Cutoff".len()],
        "{dial:?}"
    );
}

/// The whole lane is the slider: a press on the track jumps the value
/// there, and a drag sweeps the range across the lane's own width.
#[test]
fn a_slider_takes_a_track_press_and_drags_across_its_width() {
    let mut ui = Ui::default();
    let mut v = 0.0;
    let step = |ui: &mut Ui, v: &mut f64, pointer: PointerInput| {
        let tree = col([slider(ui, "s", "S", v, 0.0..=1.0).el.into_el()]).w(400.);
        ui.frame(tree, None, pointer, 0.016).unwrap();
    };
    let at = |x: f64, y: f64, down: bool| PointerInput {
        pos: Some(Point::new(x, y)),
        buttons: Buttons::default().set(Button::Primary, down),
        ..PointerInput::default()
    };
    step(&mut ui, &mut v, PointerInput::default());
    let lane = ui.scene().unwrap().surface("s").unwrap().frame;
    let y = lane.y + lane.size.height / 2.0;
    // The thumb sits at the left end; half-way along the track is 0.5.
    let grip = lane.size.height * 0.35 / 0.45;
    let half = lane.x + grip / 2.0 + (lane.size.width - grip) / 2.0;
    step(&mut ui, &mut v, at(half, y, true));
    step(&mut ui, &mut v, at(half, y, true));
    assert!((v - 0.5).abs() < 0.02, "the press jumped the value: {v}");
    // A quarter of the travel further is a quarter of the range further.
    let quarter = (lane.size.width - grip) / 4.0;
    step(&mut ui, &mut v, at(half + quarter, y, true));
    step(&mut ui, &mut v, at(half + quarter, y, false));
    assert!((v - 0.75).abs() < 0.02, "the drag spans the lane: {v}");
}

#[test]
fn a_flat_slider_has_a_square_cornered_thumb_aligned_with_its_origin_tick() {
    for vertical in [false, true] {
        let mut ui = Ui::default();
        let mut value = 0.25;
        let control = slider(
            &mut ui,
            "s",
            "S",
            &mut value,
            Domain::new(0.0..=1.0).origin(0.25),
        )
        .el
        .quiet()
        .flat();
        let lane = if vertical {
            control.vertical().el().h(160.)
        } else {
            control.el().w(160.)
        };
        ui.frame(lane, None, Input::default(), 0.016).unwrap();
        let scene = ui.scene().unwrap();
        let marker = |thickness: f64| {
            scene
                .surfaces()
                .find(|surface| {
                    let length = if vertical {
                        surface.frame.size.height
                    } else {
                        surface.frame.size.width
                    };
                    (length - thickness).abs() < 1e-6
                })
                .unwrap()
        };
        let center = |frame: morf_layout::Frame| {
            let (x, y) = frame.center();
            if vertical { y } else { x }
        };
        let thumb = marker(4.);
        assert_eq!(thumb.rect.expect("rectangular thumb outline").radius(), 0.);
        let (tick, thumb) = (center(marker(1.).frame), center(thumb.frame));
        assert!(
            (tick - thumb).abs() < 1e-6,
            "vertical={vertical}: tick {tick}, thumb {thumb}"
        );
    }
}

/// A value set from outside glides the thumb over; the value itself,
/// and what the slider reports, are exact from the first frame.
#[test]
fn a_slider_thumb_glides_to_a_value_set_from_outside() {
    let mut ui = Ui::default();
    let frame = |ui: &mut Ui, mut v: f64| {
        let Response { el: fader, changed } = slider(ui, "s", "S", &mut v, 0.0..=1.0);
        assert!(!changed && (v == 0.0 || v == 1.0), "the value is untouched");
        let tree = col([fader.el()]).w(400.);
        let animating = ui
            .frame(tree, None, Input::default(), 0.016)
            .unwrap()
            .animating;
        let scene = ui.scene().unwrap();
        let lane = scene.surface("s").unwrap().frame;
        let grip = lane.size.height * 0.35 / 0.45;
        let thumb = scene
            .surfaces()
            .find(|s| (s.frame.size.width - grip).abs() < 1e-6 && s.frame.y >= lane.y)
            .expect("the thumb")
            .frame;
        ((thumb.x - lane.x) / (lane.size.width - grip), animating)
    };
    assert_eq!(frame(&mut ui, 0.0).0, 0.0);
    // The tree is built before the frame steps its tween: one frame late.
    assert!(frame(&mut ui, 1.0).1);
    let (mid, animating) = frame(&mut ui, 1.0);
    assert!(
        animating && 0.0 < mid && mid < 1.0,
        "between the ends: {mid}"
    );
    let mut prev = mid;
    for _ in 0..100 {
        let (t, animating) = frame(&mut ui, 1.0);
        assert!(t >= prev - 1e-9, "went back: {t} after {prev}");
        prev = t;
        if !animating {
            assert!((t - 1.0).abs() < 1e-9, "lands on the value: {t}");
            return;
        }
    }
    panic!("never settled");
}

/// Every widget hands back what happened with its element: a key that edits
/// the field says changed, a key that only moves the caret does not, and an
/// arrow on a focused slider does.
#[test]
fn a_widget_reports_a_change_only_when_its_value_moved() {
    let key = |k: Key| Input {
        keys: vec![KeyPress {
            key: k,
            mods: Mods::default(),
        }],
        ..Input::default()
    };
    let mut ui = Ui::default();
    let (mut s, mut v) = (String::from("ab"), 0.5);
    // One tree and one frame; the tree reads the keys of the frame before.
    let mut step = |ui: &mut Ui, focus: &str, input: Input| {
        let Response {
            el: field,
            changed: typed,
        } = text_input(ui, "f", &mut s);
        let Response {
            el: fader,
            changed: moved,
        } = slider(ui, "s", "S", &mut v, 0.0..=1.0);
        ui.frame(col([field, fader.el()]), None, input, 0.016)
            .unwrap();
        ui.focus(focus);
        (typed, moved)
    };
    assert_eq!(step(&mut ui, "f", Input::default()), (false, false));
    step(&mut ui, "f", key(Key::Left));
    assert_eq!(step(&mut ui, "f", key(Key::Delete)), (false, false));
    assert_eq!(step(&mut ui, "s", key(Key::Right)), (true, false));
    assert_eq!(step(&mut ui, "s", Input::default()), (false, true));
    assert_eq!(step(&mut ui, "s", Input::default()), (false, false));
    assert_eq!(s, "b");
    assert!((v - 0.51).abs() < 1e-12, "{v}");
}

/// Every control takes a label; a switch and a drag number, which draw no
/// text of their own, still carry it as their accessible name.
#[test]
fn a_toggle_and_a_drag_value_are_named_by_their_label() {
    let mut ui = Ui::default();
    let (mut on, mut bpm) = (false, 120.0);
    let name = |el: El| {
        el.payload()
            .semantics
            .as_ref()
            .and_then(|s| s.label.clone())
    };
    let sw = toggle(&mut ui, "sw", "Bypass", &mut on).el.el();
    assert_eq!(name(sw).as_deref(), Some("Bypass"));
    let tempo = drag_value(&mut ui, "bpm", "Tempo", &mut bpm, 20.0..=300.0)
        .el
        .el();
    assert_eq!(name(tempo).as_deref(), Some("Tempo"));
    let unnamed = toggle(&mut ui, "sw2", "", &mut on).el.el();
    assert_eq!(name(unnamed), None, "an empty label names nothing");
}

/// An instant domain draws the value of this frame: a value set from
/// outside lands at once and nothing is left animating.
#[test]
fn an_instant_slider_thumb_lands_on_the_value_in_one_frame() {
    let mut ui = Ui::default();
    let frame = |ui: &mut Ui, mut v: f64| {
        let r = slider(ui, "s", "S", &mut v, Domain::new(0.0..=1.0).instant());
        let tree = col([r.el.el()]).w(400.);
        let animating = ui
            .frame(tree, None, Input::default(), 0.016)
            .unwrap()
            .animating;
        let scene = ui.scene().unwrap();
        let lane = scene.surface("s").unwrap().frame;
        let grip = lane.size.height * 0.35 / 0.45;
        let thumb = scene
            .surfaces()
            .find(|s| (s.frame.size.width - grip).abs() < 1e-6 && s.frame.y >= lane.y)
            .expect("the thumb")
            .frame;
        ((thumb.x - lane.x) / (lane.size.width - grip), animating)
    };
    assert_eq!(frame(&mut ui, 0.0).0, 0.0);
    let (t, animating) = frame(&mut ui, 1.0);
    assert!(
        (t - 1.0).abs() < 1e-9 && !animating,
        "at {t}, animating {animating}"
    );
}
