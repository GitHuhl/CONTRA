use morf::prelude::*;

fn options(height: f64) -> ListOptions {
    ListOptions {
        overscan: 0.0,
        ..ListOptions::new(100.0, height)
    }
}
fn resolve(ui: &mut Ui, el: El) {
    ui.frame(el, None, Input::default(), 0.016).unwrap();
}

#[test]
fn million_uniform_rows_construct_only_viewport_and_overscan() {
    let mut ui = Ui::default();
    let mut list = ListState::uniform_count(1_000_000, 20.0);
    let mut built = 0;
    let opts = ListOptions {
        overscan: 40.0,
        ..options(200.0)
    };
    let tree = uniform_list(&mut ui, "rows", &mut list, opts, |_, row| {
        built += 1;
        assert!(row.index < 12);
        block(100.0, 20.0)
    });
    assert_eq!(built, 12);
    assert_eq!(tree.changed.rows_built, built);
    assert_eq!(tree.changed.visible, 0..10);
    resolve(&mut ui, tree.el);
    let surface = ui.scene().unwrap().surface("rows").unwrap();
    assert_eq!(surface.content.height, 20_000_000.0);
    assert!(
        ui.scene().unwrap().surfaces().count() < 50,
        "retained scene contains only built rows"
    );
    list.scroll_to_item(500_000, ScrollTo::Start);
    built = 0;
    let tree = uniform_list(&mut ui, "rows", &mut list, opts, |_, row| {
        built += 1;
        assert!((499_998..500_012).contains(&row.index));
        block(100.0, 20.0)
    });
    assert_eq!(built, 14);
    assert_eq!(tree.changed.visible, 500_000..500_010);
    resolve(&mut ui, tree.el);
    assert_eq!(ui.scroll("rows"), [0.0, 10_000_000.0]);
    let row = ui.scene().unwrap().surface("rows/item/500000").unwrap();
    assert_eq!(row.frame.y, 0.0, "constructed and drawn offsets agree");
}

#[test]
fn variable_measurements_fill_viewport_and_index_updates_preserve_anchor() {
    let mut ui = Ui::default();
    let mut list = ListState::variable(0..100_000, 100.0);
    let mut built = 0;
    let tree = variable_list(&mut ui, "rows", &mut list, options(200.0), |_, row| {
        built += 1;
        let height = if row.index % 2 == 0 { 10.0 } else { 30.0 };
        ListRow::new(block(100.0, height), height)
    });
    assert_eq!(
        built, 10,
        "actual heights rather than estimates fill the viewport"
    );
    assert_eq!(tree.changed.visible, 0..10);
    resolve(&mut ui, tree.el);
    list.scroll_to_item(10, ScrollTo::Start);
    let tree = variable_list(&mut ui, "rows", &mut list, options(200.0), |_, row| {
        ListRow::new(block(100.0, row.height), row.height)
    });
    resolve(&mut ui, tree.el);
    assert_eq!(list.scroll_offset(), 200.0);
    assert!(list.set_height(0, 50.0));
    assert_eq!(list.scroll_offset(), 240.0);
    let tree = variable_list(&mut ui, "rows", &mut list, options(200.0), |_, row| {
        ListRow::new(block(100.0, row.height), row.height)
    });
    resolve(&mut ui, tree.el);
    assert_eq!(
        ui.scene().unwrap().surface("rows/item/10").unwrap().frame.y,
        0.0
    );
    assert!(!list.set_height(100_000, 2.0));
    assert!(!list.set_height(0, f64::NAN));
    assert!(!list.set_height(0, f64::INFINITY));
    assert!(!list.set_height(0, -1.0));
    assert!(!list.set_height(0, 0.0));
}

#[test]
fn edits_and_reorders_keep_the_same_key_and_pixel_offset() {
    let mut ui = Ui::default();
    let mut list = ListState::uniform(10..20, 20.0);
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, _| {
        block(100.0, 20.0)
    });
    resolve(&mut ui, tree.el);
    ui.set_scroll("rows", [0.0, 65.0]);
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, _| {
        block(100.0, 20.0)
    });
    resolve(&mut ui, tree.el);
    list.splice(0..0, [90, 91]);
    assert_eq!(list.scroll_offset(), 105.0);
    list.set_items([19, 18, 17, 16, 15, 14, 13, 12, 11, 10, 90, 91]);
    assert_eq!(list.scroll_offset(), 125.0);
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, _| {
        block(100.0, 20.0)
    });
    assert_eq!(tree.changed.visible.start, 6);
    resolve(&mut ui, tree.el);
    assert_eq!(
        ui.scene().unwrap().surface("rows/item/13").unwrap().frame.y,
        -5.0
    );
    list.splice(6..7, []);
    assert_eq!(list.key(6), Some(12));
    assert_eq!(list.scroll_offset(), 125.0);
}

#[test]
fn native_wheel_is_consumed_once_and_offscreen_focus_yields_to_list() {
    let mut ui = Ui::default();
    let mut list = ListState::uniform_count(100, 20.0);
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, row| {
        block(100.0, 20.0).id(row.id.field("child")).focusable()
    });
    resolve(&mut ui, tree.el);
    ui.focus("rows/item/0/child");
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, _| {
        block(100.0, 20.0)
    });
    ui.frame(
        tree.el,
        None,
        Input {
            pointer: PointerInput {
                pos: Some(Point::new(10.0, 10.0)),
                ..PointerInput::default()
            },
            wheel: Vec2::new(0.0, 80.0),
            ..Input::default()
        },
        0.016,
    )
    .unwrap();
    assert_eq!(ui.scroll("rows"), [0.0, 80.0]);
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, _| {
        block(100.0, 20.0)
    });
    assert_eq!(tree.changed.visible, 4..6);
    resolve(&mut ui, tree.el);
    assert_eq!(ui.scroll("rows"), [0.0, 80.0]);
    // A genuinely retained focused descendant is transferred, not silently lost.
    list.focus_item(0);
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, row| {
        block(100.0, 20.0).id(row.id.field("child")).focusable()
    });
    resolve(&mut ui, tree.el);
    ui.focus("rows/item/0/child");
    ui.set_scroll("rows", [0.0, 80.0]);
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, _| {
        block(100.0, 20.0)
    });
    assert_eq!(tree.changed.active, Some(0));
    assert!(ui.focused("rows"));
    resolve(&mut ui, tree.el);
}

#[test]
fn keyboard_can_focus_and_activate_a_previously_unbuilt_row() {
    let mut ui = Ui::default();
    let mut list = ListState::uniform_count(100_000, 20.0);
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, _| {
        block(100.0, 20.0)
    });
    resolve(&mut ui, tree.el);
    ui.focus("rows");
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, _| {
        block(100.0, 20.0)
    });
    ui.frame(
        tree.el,
        None,
        Input {
            keys: vec![KeyPress {
                key: Key::End,
                mods: Mods::default(),
            }],
            ..Input::default()
        },
        0.016,
    )
    .unwrap();
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, _| {
        block(100.0, 20.0)
    });
    assert_eq!(tree.changed.visible, 99_998..100_000);
    assert_eq!(tree.changed.rows_built, 2);
    assert!(ui.focused("rows/item/99999"));
    ui.frame(
        tree.el,
        None,
        Input {
            keys: vec![KeyPress {
                key: Key::Enter,
                mods: Mods::default(),
            }],
            ..Input::default()
        },
        0.016,
    )
    .unwrap();
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, _| {
        block(100.0, 20.0)
    });
    assert_eq!(tree.changed.activated, Some(99_999));
}

#[test]
fn shrinking_tail_constructs_newly_exposed_rows_in_the_same_build() {
    let mut ui = Ui::default();
    let mut list = ListState::variable(0..100, 100.0);
    list.scroll_to_item(99, ScrollTo::End);
    let tree = variable_list(&mut ui, "rows", &mut list, options(200.0), |_, _| {
        ListRow::new(block(100.0, 1.0), 1.0)
    });
    assert_eq!(tree.changed.visible, 0..100);
    assert_eq!(tree.changed.rendered, 0..100);
    assert_eq!(tree.changed.rows_built, 100);
    resolve(&mut ui, tree.el);
    assert_eq!(list.scroll_offset(), 0.0);
    assert_eq!(
        ui.scene().unwrap().surface("rows").unwrap().content.height,
        100.0
    );
}

#[test]
fn scroll_alignment_empty_lists_and_invalid_offsets() {
    let mut ui = Ui::default();
    let mut list = ListState::uniform_count(20, 20.0);
    for (align, expected) in [
        (ScrollTo::Start, 200.0),
        (ScrollTo::Center, 170.0),
        (ScrollTo::End, 140.0),
    ] {
        list.scroll_to_item(10, align);
        let tree = uniform_list(&mut ui, "rows", &mut list, options(80.0), |_, _| {
            block(100.0, 20.0)
        });
        assert_eq!(list.scroll_offset(), expected);
        resolve(&mut ui, tree.el);
    }
    assert!(!ui.set_scroll("rows", [f64::NAN, 0.0]));
    assert_eq!(ui.scroll("rows"), [0.0, 140.0]);
    assert!(ui.set_scroll("rows", [-10.0, -10.0]));
    assert_eq!(ui.scroll("rows"), [0.0, 0.0]);
    list.set_items([]);
    let tree = uniform_list(&mut ui, "rows", &mut list, options(80.0), |_, _| {
        panic!("empty collection built a row")
    });
    assert_eq!(tree.changed.rows_built, 0);
    assert!(!list.scroll_to_item(0, ScrollTo::Start));
    resolve(&mut ui, tree.el);
}

#[test]
#[should_panic(expected = "duplicate list key")]
fn duplicate_keys_are_rejected() {
    let _ = ListState::uniform([1, 1], 20.0);
}

#[test]
fn tab_focus_in_overscan_reveals_the_row_and_keeps_child_focus() {
    let mut ui = Ui::default();
    let mut list = ListState::uniform_count(100, 20.0);
    let opts = ListOptions {
        overscan: 40.0,
        ..options(40.0)
    };
    let tree = uniform_list(&mut ui, "rows", &mut list, opts, |_, row| {
        block(100.0, 20.0).id(row.id.field("child")).focusable()
    });
    resolve(&mut ui, tree.el);
    ui.focus("rows/item/3/child");
    let tree = uniform_list(&mut ui, "rows", &mut list, opts, |_, row| {
        block(100.0, 20.0).id(row.id.field("child")).focusable()
    });
    assert_eq!(list.scroll_offset(), 40.0);
    assert!(ui.focused("rows/item/3/child"));
    resolve(&mut ui, tree.el);
}

#[test]
fn a_model_edit_keeps_wheel_input_that_landed_after_the_last_build() {
    let mut ui = Ui::default();
    let mut list = ListState::uniform(0..100, 20.0);
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, _| {
        block(100.0, 20.0)
    });
    ui.frame(
        tree.el,
        None,
        Input {
            pointer: PointerInput {
                pos: Some(Point::new(10.0, 10.0)),
                ..PointerInput::default()
            },
            wheel: Vec2::new(0.0, 80.0),
            ..Input::default()
        },
        0.016,
    )
    .unwrap();
    list.splice(0..0, [100, 101]);
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, _| {
        block(100.0, 20.0)
    });
    assert_eq!(list.scroll_offset(), 120.0);
    assert_eq!(list.key(tree.changed.visible.start), Some(4));
    resolve(&mut ui, tree.el);
}

#[test]
fn a_large_collection_does_not_relax_the_next_ordinary_frames_extent_guard() {
    let mut ui = Ui::default();
    let mut list = ListState::uniform_count(100_000, 20.0);
    let tree = uniform_list(&mut ui, "rows", &mut list, options(40.0), |_, _| {
        block(100.0, 20.0)
    });
    resolve(&mut ui, tree.el);
    assert!(
        ui.frame(block(100.0, 2_000_000.0), None, Input::default(), 0.016)
            .is_err()
    );
}

#[test]
#[should_panic(expected = "invalid list height")]
fn overflowing_total_height_is_rejected() {
    let _ = ListState::uniform_count(2, f64::MAX);
}

#[test]
fn a_million_row_list_keeps_its_extent_when_the_subtree_is_memoized() {
    let mut ui = Ui::default();
    let mut list = ListState::uniform_count(1_000_000, 20.0);
    let mut calls = 0;
    for _ in 0..3 {
        let tree = ui.memo("cached", (), |ui| {
            uniform_list(ui, "rows", &mut list, options(40.0), |_, _| {
                calls += 1;
                block(100.0, 20.0)
            })
            .el
        });
        resolve(&mut ui, tree);
        assert_eq!(
            ui.scene().unwrap().surface("rows").unwrap().content.height,
            20_000_000.0
        );
    }
    assert_eq!(calls, 2, "memo reuse does not rerun row constructors");
}

#[test]
fn invalid_extent_declarations_are_rejected() {
    for extent in [-1.0, 0.0, f64::NAN, f64::INFINITY, f64::MAX] {
        let mut ui = Ui::default();
        let mut tree = col([block(100.0, 20.0)]).size(100.0, 40.0).scroll();
        tree.payload_mut().extras_mut().virtual_scroll_extent = Some(extent);
        assert!(ui.frame(tree, None, Input::default(), 0.016).is_err());
    }
    let mut ui = Ui::default();
    let mut tree = block(100.0, 2_000_000.0);
    tree.payload_mut().extras_mut().virtual_scroll_extent = Some(2_000_000.0);
    assert!(
        ui.frame(tree, None, Input::default(), 0.016).is_err(),
        "ordinary nodes cannot declare a virtual extent"
    );
}

#[test]
fn variable_height_overflow_is_rejected_without_changing_the_index() {
    let mut list = ListState::variable([10, 20], 1.0);
    let huge = f64::MAX * 0.75;
    assert!(list.set_height(0, huge));
    assert!(!list.set_height(1, huge));
    assert_eq!(list.height(1), Some(1.0));
    assert!(list.total_height().is_finite());
}

#[test]
fn tree_budgets_are_checked_before_ui_recursion_and_keep_the_previous_scene() {
    let mut ui = Ui::default();
    resolve(&mut ui, block(10.0, 10.0).id("previous"));
    let mut deep = block(1.0, 1.0);
    for _ in 0..10_000 {
        deep = col([deep]);
    }
    assert!(matches!(
        ui.frame(deep, None, Input::default(), 0.016),
        Err(morf_scene::SceneError::Layout(
            morf_layout::Error::BudgetExceeded
        ))
    ));
    assert!(ui.scene().unwrap().surface("previous").is_some());
    let wide = col((0..4096).map(|_| block(1.0, 1.0)));
    assert!(matches!(
        ui.frame(wide, None, Input::default(), 0.016),
        Err(morf_scene::SceneError::Layout(
            morf_layout::Error::BudgetExceeded
        ))
    ));
    assert!(ui.scene().unwrap().surface("previous").is_some());
}

fn budget_tree(nodes: usize) -> El {
    col((1..nodes).map(|_| block(1.0, 1.0)))
}

#[test]
fn default_ui_limits_keep_the_exact_node_boundary() {
    let mut ui = Ui::default();
    assert_eq!(ui.layout_limits(), morf_layout::Limits::default());
    resolve(&mut ui, budget_tree(4096));
    assert!(matches!(
        ui.frame(budget_tree(4097), None, Input::default(), 0.016),
        Err(morf_scene::SceneError::Layout(
            morf_layout::Error::BudgetExceeded
        ))
    ));
}

#[test]
fn per_ui_node_limits_allow_larger_bounded_trees_without_changing_other_windows() {
    let mut ui = Ui::default();
    let limits = morf_layout::Limits {
        nodes: 8192,
        ..ui.layout_limits()
    };
    ui.set_layout_limits(limits).unwrap();
    let frame = ui
        .frame(budget_tree(6234), None, Input::default(), 0.016)
        .unwrap();
    assert_eq!(frame.scene.layout.all().len(), 6234);
    assert_eq!(
        Ui::default().layout_limits(),
        morf_layout::Limits::default()
    );
    assert!(matches!(
        ui.frame(budget_tree(8193), None, Input::default(), 0.016),
        Err(morf_scene::SceneError::Layout(
            morf_layout::Error::BudgetExceeded
        ))
    ));
}

#[test]
fn smaller_node_limits_are_enforced_at_the_exact_boundary() {
    let mut ui = Ui::default();
    ui.set_layout_limits(morf_layout::Limits {
        nodes: 3,
        ..ui.layout_limits()
    })
    .unwrap();
    resolve(&mut ui, budget_tree(3));
    let previous = ui.scene_snapshot().unwrap();
    assert!(matches!(
        ui.frame(budget_tree(4), None, Input::default(), 0.016),
        Err(morf_scene::SceneError::Layout(
            morf_layout::Error::BudgetExceeded
        ))
    ));
    assert!(std::sync::Arc::ptr_eq(
        &previous,
        &ui.scene_snapshot().unwrap()
    ));
}

#[test]
fn raised_node_limits_cover_cold_and_reused_memo_trees() {
    let mut ui = Ui::default();
    ui.set_layout_limits(morf_layout::Limits {
        nodes: 8192,
        ..ui.layout_limits()
    })
    .unwrap();
    let mut calls = 0;
    for _ in 0..3 {
        let tree = ui.memo("large", (), |_| {
            calls += 1;
            budget_tree(6234)
        });
        resolve(&mut ui, tree);
    }
    assert_eq!(calls, 1, "retained expansion uses the same raised budget");
}

#[test]
fn lowering_node_limits_rejects_an_already_retained_memo() {
    let mut ui = Ui::default();
    let mut calls = 0;
    for _ in 0..2 {
        let tree = ui.memo("panel", (), |_| {
            calls += 1;
            budget_tree(65)
        });
        resolve(&mut ui, tree);
    }
    let previous = ui.scene_snapshot().unwrap();
    ui.set_layout_limits(morf_layout::Limits {
        nodes: 32,
        ..ui.layout_limits()
    })
    .unwrap();
    let tree = ui.memo("panel", (), |_| {
        calls += 1;
        budget_tree(65)
    });
    assert!(matches!(
        ui.frame(tree, None, Input::default(), 0.016),
        Err(morf_scene::SceneError::Layout(
            morf_layout::Error::BudgetExceeded
        ))
    ));
    assert_eq!(calls, 1, "the warm memo itself must be budget checked");
    assert!(std::sync::Arc::ptr_eq(
        &previous,
        &ui.scene_snapshot().unwrap()
    ));
}

#[test]
fn node_and_depth_limits_remain_independent() {
    let deep = || {
        let mut tree = block(1.0, 1.0);
        for _ in 0..65 {
            tree = col([tree]);
        }
        tree
    };
    let mut ui = Ui::default();
    ui.set_layout_limits(morf_layout::Limits {
        nodes: 8192,
        ..ui.layout_limits()
    })
    .unwrap();
    assert!(matches!(
        ui.frame(deep(), None, Input::default(), 0.016),
        Err(morf_scene::SceneError::Layout(
            morf_layout::Error::BudgetExceeded
        ))
    ));
    ui.set_layout_limits(morf_layout::Limits {
        depth: 66,
        ..ui.layout_limits()
    })
    .unwrap();
    resolve(&mut ui, deep());
}

#[test]
fn changed_extent_limits_reach_scene_resolution_on_a_warm_ui() {
    let mut ui = Ui::default();
    resolve(&mut ui, block(60.0, 10.0).id("width"));
    ui.set_layout_limits(morf_layout::Limits {
        extent: 50.0,
        ..ui.layout_limits()
    })
    .unwrap();
    assert!(
        ui.frame(block(60.0, 10.0).id("width"), None, Input::default(), 0.016)
            .is_err()
    );
    ui.set_layout_limits(morf_layout::Limits {
        extent: 200.0,
        ..ui.layout_limits()
    })
    .unwrap();
    resolve(&mut ui, block(60.0, 10.0).id("width"));
}

#[test]
fn invalid_layout_limits_leave_the_current_budget_and_scene_unchanged() {
    let mut ui = Ui::default();
    resolve(&mut ui, block(10.0, 10.0).id("previous"));
    let previous = ui.scene_snapshot().unwrap();
    let limits = ui.layout_limits();
    let invalid = [
        morf_layout::Limits { nodes: 0, ..limits },
        morf_layout::Limits {
            depth: 257,
            ..limits
        },
        morf_layout::Limits {
            extent: 0.0,
            ..limits
        },
        morf_layout::Limits {
            extent: -1.0,
            ..limits
        },
        morf_layout::Limits {
            extent: f64::NAN,
            ..limits
        },
        morf_layout::Limits {
            extent: f64::INFINITY,
            ..limits
        },
    ];
    for invalid in invalid {
        assert!(matches!(
            ui.set_layout_limits(invalid),
            Err(morf_layout::Error::InvalidValue)
        ));
        assert_eq!(ui.layout_limits(), limits);
        assert!(std::sync::Arc::ptr_eq(
            &previous,
            &ui.scene_snapshot().unwrap()
        ));
    }
}

#[test]
fn retained_memos_cannot_expand_beyond_the_frame_depth_budget() {
    let mut ui = Ui::default();
    let mut calls = 0;
    for frame in 0..3 {
        let mut tree = ui.memo("deep", (), |_| {
            calls += 1;
            let mut tree = block(1.0, 1.0);
            for _ in 0..40 {
                tree = col([tree]);
            }
            tree
        });
        if frame == 2 {
            for _ in 0..30 {
                tree = col([tree]);
            }
            assert!(matches!(
                ui.frame(tree, None, Input::default(), 0.016),
                Err(morf_scene::SceneError::Layout(
                    morf_layout::Error::BudgetExceeded
                ))
            ));
        } else {
            resolve(&mut ui, tree);
        }
    }
    assert_eq!(calls, 1);
}

#[test]
fn virtual_content_allowance_does_not_expand_sibling_or_viewport_dimensions() {
    for viewport in [false, true] {
        let mut ui = Ui::default();
        let mut state = ListState::uniform_count(1_000_000, 20.0);
        let mut list = uniform_list(&mut ui, "rows", &mut state, options(40.0), |_, _| {
            block(100.0, 20.0)
        })
        .el;
        let tree = if viewport {
            list = list.h(2_000_000.0);
            list
        } else {
            row([list, block(2_000_000.0, 20.0)])
        };
        assert!(ui.frame(tree, None, Input::default(), 0.016).is_err());
    }
}

#[test]
fn retained_memos_cannot_expand_beyond_the_frame_node_budget() {
    let mut ui = Ui::default();
    for frame in 0..3 {
        let tree = ui.memo("wide", (), |_| col((0..3000).map(|_| block(1.0, 1.0))));
        if frame == 2 {
            let tree = col(std::iter::once(tree).chain((0..1100).map(|_| block(1.0, 1.0))));
            assert!(matches!(
                ui.frame(tree, None, Input::default(), 0.016),
                Err(morf_scene::SceneError::Layout(
                    morf_layout::Error::BudgetExceeded
                ))
            ));
        } else {
            resolve(&mut ui, tree);
        }
    }
}

#[test]
fn virtual_content_allowance_keeps_ordinary_intrinsic_and_scroll_aggregate_limits() {
    for intrinsic in [false, true] {
        let mut ui = Ui::default().font(Font::new(epaint_default_fonts::HACK_REGULAR).unwrap());
        let mut state = ListState::uniform_count(1_000_000, 20.0);
        let list = uniform_list(&mut ui, "rows", &mut state, options(40.0), |_, _| {
            block(100.0, 20.0)
        })
        .el;
        let sibling = if intrinsic {
            text("M").text_size(2_000_000.0).size(10.0, 10.0)
        } else {
            col([block(20.0, 600_000.0), block(20.0, 600_000.0)])
                .size(20.0, 40.0)
                .scroll()
        };
        let tree = row([list, sibling]);
        assert!(ui.frame(tree, None, Input::default(), 0.016).is_err());
    }
}

#[test]
fn invalid_delta_also_discards_deep_owned_input_without_recursive_drop() {
    let mut ui = Ui::default();
    let mut tree = block(1.0, 1.0);
    for _ in 0..10_000 {
        tree = col([tree]);
    }
    assert!(matches!(
        ui.frame(tree, None, Input::default(), f64::NAN),
        Err(morf_scene::SceneError::InvalidFrameDelta)
    ));
}

#[test]
fn motion_frames_cannot_exceed_scoped_dimensions_before_paint() {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let painted = calls.clone();
    let mut root = canvas(move |_| {
        painted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Vec::new()
    })
    .size(10.0, 10.0)
    .id("moving")
    .animate_layout();
    root.set_layout_extent_limit(100.0);
    let spec = morf_scene::SceneSpec::new(root);
    let mut resolver = morf_scene::Resolver::default();
    assert!(matches!(
        resolver.resolve_after(
            &spec,
            &mut |_, _, mut frame| {
                frame.size.height = 200.0;
                frame
            },
            None
        ),
        Err(morf_scene::SceneError::Layout(
            morf_layout::Error::BudgetExceeded
        ))
    ));
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[test]
fn astronomic_implicit_count_builds_only_visible_rows_and_focuses_exact_last_key() {
    let count = usize::try_from(1_000_000_000_000_u64).unwrap_or(1_000_000_000);
    let mut state = ListState::uniform_count(count, 20.0);
    let mut ui = Ui::default();
    for target in [0, count / 2, count - 1, 0, count - 1] {
        assert!(state.focus_item(target));
        for _ in 0..3 {
            let mut built = Vec::new();
            let tree = uniform_list(&mut ui, "implicit", &mut state, options(80.0), |_, row| {
                assert_eq!(row.key, row.index as u64);
                built.push(row.index);
                block(100.0, 20.0)
            });
            assert!(tree.changed.rows_built <= 4, "{:?}", tree.changed);
            assert!(tree.changed.visible.contains(&target));
            assert!(built.contains(&target));
            assert_eq!(state.active(), Some(target as u64));
            resolve(&mut ui, tree.el);
            assert_eq!(
                ui.focus_key(),
                Some(format!("implicit/item/{target}").as_str())
            );
            assert!(ui.scene().unwrap().surfaces().count() < 20);
        }
    }
    assert_eq!(state.key(count - 1), Some((count - 1) as u64));
    assert_eq!(state.key(count), None);
}

#[test]
fn implicit_and_keyed_frames_keep_equivalent_focus_and_scroll_across_explicit_edits() {
    fn frame(ui: &mut Ui, state: &mut ListState) -> ListEvent {
        let tree = uniform_list(ui, "rows", state, options(80.0), |_, _| block(100.0, 20.0));
        let changed = tree.changed;
        resolve(ui, tree.el);
        changed
    }
    let mut implicit = ListState::uniform_count(20, 20.0);
    let mut keyed = ListState::uniform(0..20, 20.0);
    let mut implicit_ui = Ui::default();
    let mut keyed_ui = Ui::default();
    implicit.focus_item(7);
    keyed.focus_item(7);
    assert_eq!(
        frame(&mut implicit_ui, &mut implicit),
        frame(&mut keyed_ui, &mut keyed)
    );
    assert_eq!(implicit_ui.focus_key(), Some("rows/item/7"));
    implicit.splice(0..2, [90, 91, 92]);
    keyed.splice(0..2, [90, 91, 92]);
    assert_eq!(
        frame(&mut implicit_ui, &mut implicit),
        frame(&mut keyed_ui, &mut keyed)
    );
    assert_eq!(implicit_ui.focus_key(), keyed_ui.focus_key());
    assert_eq!(implicit_ui.scroll("rows"), keyed_ui.scroll("rows"));
    assert_eq!(implicit_ui.focus_key(), Some("rows/item/7"));
    implicit.focus_item(19); // capture permanent key before reorder
    keyed.focus_item(19);
    let reordered = (2..20).rev().chain([90, 91, 92]).collect::<Vec<_>>();
    implicit.set_items(reordered.clone());
    keyed.set_items(reordered);
    assert_eq!(
        frame(&mut implicit_ui, &mut implicit),
        frame(&mut keyed_ui, &mut keyed)
    );
    assert_eq!(implicit_ui.focus_key(), keyed_ui.focus_key());
    assert_eq!(implicit_ui.scroll("rows"), keyed_ui.scroll("rows"));
    assert_eq!(implicit_ui.focus_key(), Some("rows/item/18"));
    implicit.set_items([7, 90]);
    keyed.set_items([7, 90]);
    for _ in 0..2 {
        assert_eq!(
            frame(&mut implicit_ui, &mut implicit),
            frame(&mut keyed_ui, &mut keyed)
        );
        assert_eq!(implicit_ui.focus_key(), keyed_ui.focus_key());
        assert_eq!(implicit_ui.scroll("rows"), keyed_ui.scroll("rows"));
    }
}
