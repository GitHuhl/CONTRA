use super::pool::{ContentState, bucket};
use morf_weld::analytic::{PARAM_BYTES, dirty_ranges};
#[test]
fn aborted_encoder_does_not_mark_texture_rendered() {
    let a = [1; PARAM_BYTES];
    let b = [2; PARAM_BYTES];
    let mut state = ContentState {
        uploaded: Some(a),
        rendered: Some(a),
        pending: None,
    };
    state.uploaded = Some(b);
    state.pending = Some(b);
    state.aborted();
    assert!(state.needs_render(&b));
    assert_eq!(dirty_ranges(state.uploaded.as_ref(), &b).count(), 0);
}
#[test]
fn submission_commits_but_does_not_claim_gpu_completion() {
    let p = [3; PARAM_BYTES];
    let mut s = ContentState {
        pending: Some(p),
        ..Default::default()
    };
    assert!(s.needs_render(&p));
    s.submitted();
    assert!(!s.needs_render(&p));
    assert!(s.pending.is_none());
}
#[test]
fn return_to_old_value_after_abort_reuses_the_old_texture() {
    let a = [1; PARAM_BYTES];
    let mut s = ContentState {
        rendered: Some(a),
        uploaded: Some([2; PARAM_BYTES]),
        pending: Some([2; PARAM_BYTES]),
    };
    s.aborted();
    assert!(!s.needs_render(&a));
    assert_eq!(
        dirty_ranges(s.uploaded.as_ref(), &a).collect::<Vec<_>>(),
        vec![0..PARAM_BYTES]
    );
}
#[test]
fn size_buckets_are_bounded_and_cover_request() {
    for v in 1..4097 {
        let b = bucket([v, v], 4096);
        assert!(b[0] >= v && b[0] <= 4096);
        assert_eq!(b[0] % 64, 0);
    }
}
#[test]
fn non_multiple_device_limit_does_not_overflow() {
    assert_eq!(bucket([65535, 1], 65535), [65535, 64]);
}
#[test]
fn sparse_dirty_ranges_are_coalesced_without_painting_everything() {
    let old = [0; PARAM_BYTES];
    let mut new = old;
    new[16] = 1;
    new[32] = 2;
    new[80] = 3;
    assert_eq!(
        dirty_ranges(Some(&old), &new).collect::<Vec<_>>(),
        vec![16..48, 80..96]
    );
}
#[test]
fn weld_uniform_layout_matches_the_host() {
    let shader = morf_shaders::ShaderId::Weld.artifact();
    for name in ["vs_main", "fs_hybrid"] {
        assert!(shader.entry_point(name).is_some(), "missing {name}");
    }

    let layout = shader.binding("u").unwrap().uniform_layout.unwrap();
    assert_eq!(layout.size, PARAM_BYTES as u32);
    assert_eq!(
        layout.members.iter().map(|m| m.offset).collect::<Vec<_>>(),
        [0, 16, 32, 48]
    );
    assert_eq!(layout.members[3].array_stride, Some(96));

    let boundary = shader.binding("boundary").unwrap();
    assert_eq!(boundary.binding, 1);
    let layout = boundary.uniform_layout.unwrap();
    assert_eq!(layout.size, morf_weld::boundary::BOUNDARY_BYTES as u32);
    assert_eq!(layout.members[0].array_stride, Some(48));
}

#[test]
fn weld_n_uniform_layout_matches_the_host() {
    let shader = morf_shaders::ShaderId::WeldN.artifact();
    for name in ["vs_main", "fs_hybrid"] {
        assert!(shader.entry_point(name).is_some(), "missing {name}");
    }

    let layout = shader.binding("u").unwrap().uniform_layout.unwrap();
    assert_eq!(layout.size, morf_weld::pack_n::WELD_N_UNIFORM_BYTES as u32);
    assert_eq!(
        layout.members.iter().map(|m| m.offset).collect::<Vec<_>>(),
        [0, 16, 32]
    );

    let sources = shader.binding("sources").unwrap();
    assert_eq!(sources.group, 0);
    assert_eq!(sources.binding, 1);
    assert_eq!(sources.kind, morf_shaders::BindingKind::Texture2d);
}

#[test]
fn weld_backend_dispatch_keeps_legacy_for_three_and_routes_more_to_weld_n() {
    use super::WeldBackend;

    assert_eq!(WeldBackend::parse("weld_n"), WeldBackend::WeldN);
    assert_eq!(WeldBackend::parse("WELD_N"), WeldBackend::WeldN);
    assert_eq!(WeldBackend::parse("legacy3"), WeldBackend::Legacy3);
    assert_eq!(WeldBackend::parse("auto"), WeldBackend::Auto);

    // Default Auto keeps <= 3 on legacy weld.wgsl, dispatches > 3 to WeldN.
    assert!(!WeldBackend::Auto.use_weld_n(1, true).unwrap());
    assert!(!WeldBackend::Auto.use_weld_n(3, true).unwrap());
    assert!(WeldBackend::Auto.use_weld_n(4, true).unwrap());
    assert!(WeldBackend::Auto.use_weld_n(64, true).unwrap());
    assert!(WeldBackend::Auto.use_weld_n(4, false).is_err());

    // Forced WeldN handles 1..=64; Legacy3 rejects > 3.
    assert!(WeldBackend::WeldN.use_weld_n(2, true).unwrap());
    assert!(WeldBackend::WeldN.use_weld_n(16, true).unwrap());
    assert!(WeldBackend::WeldN.use_weld_n(65, true).is_err());
    assert!(!WeldBackend::Legacy3.use_weld_n(3, true).unwrap());
    assert!(WeldBackend::Legacy3.use_weld_n(4, true).is_err());
}
