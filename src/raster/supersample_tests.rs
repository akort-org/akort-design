use super::*;
use crate::ir::{
    AutoLayout, BlendMode, Effect, EffectKind, ExpandedInstance, NodeKind, NodeRecord,
};

fn make_rect(id: &str, effects: Vec<Effect>) -> NodeRecord {
    NodeRecord {
        id: NodeId::new(id),
        kind: NodeKind::Rectangle,
        name: id.to_owned(),
        width: 100.0,
        height: 100.0,
        effects,
        ..NodeRecord::default()
    }
}

fn layer_blur(radius: f32) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::LayerBlur { radius },
    }
}

fn bg_blur(radius: f32) -> Effect {
    Effect {
        visible: true,
        blend_mode: BlendMode::Normal,
        kind: EffectKind::BackgroundBlur { radius },
    }
}

#[test]
fn f183_uncapped_halo_for_large_blur_and_nested_chain_fallback() {
    let mut doc = AkDesignDocument::default();
    let rect = make_rect("blur-128", vec![layer_blur(128.0)]);
    doc.nodes.insert(rect.id.clone(), rect);
    let resolved = ResolvedView::default();
    let budget = RequestMemoryBudget::default();

    assert_eq!(
        compute_supersample_halo_pad(&doc, &resolved, None, 1.0),
        128
    );
    match plan_banded_supersample(&doc, &resolved, None, &budget, 1280, 800, 1.0) {
        SupersamplePlan::Active {
            pad, multi_band, ..
        } => {
            assert_eq!(pad, 128);
            assert!(multi_band);
        }
        other => panic!("expected Active banded 2x with pad=128, got {other:?}"),
    }

    let mut parent = make_rect("parent-blur", vec![layer_blur(128.0)]);
    parent.kind = NodeKind::Frame;
    parent.children = vec![NodeId::new("blur-128")];
    doc.nodes.insert(parent.id.clone(), parent);

    assert_eq!(
        compute_supersample_halo_pad(&doc, &resolved, None, 1.0),
        256
    );
    assert!(matches!(
        plan_banded_supersample(&doc, &resolved, None, &budget, 1280, 800, 1.0),
        SupersamplePlan::BudgetFallback { .. }
    ));
    assert!(matches!(
        plan_banded_supersample(&doc, &resolved, None, &budget, 128, 128, 1.0),
        SupersamplePlan::Active {
            pad: 0,
            multi_band: false,
            ..
        }
    ));
}

#[test]
fn f183_halo_respects_resolved_instance_overrides_and_visibility() {
    let doc = AkDesignDocument::default();
    let mut resolved = ResolvedView::default();
    let mut effective = make_rect(
        "inst-child",
        vec![Effect {
            visible: true,
            blend_mode: BlendMode::Normal,
            kind: EffectKind::DropShadow {
                color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
                offset_x: 0.0,
                offset_y: 200.0,
                radius: 20.0,
                spread: 10.0,
                show_shadow_behind_node: true,
            },
        }],
    );
    resolved.instances.insert(
        OccurrenceId::new("inst/child"),
        ExpandedInstance {
            occurrence_id: OccurrenceId::new("inst/child"),
            source_node_id: NodeId::new("inst-child"),
            component_id: None,
            parent: None,
            children: Vec::new(),
            effective_node: effective.clone(),
        },
    );
    // DropShadow: blur = ceil(20*3) = 60, offset_y = 400, spread = 20 -> 480 / 2 = 240 output px.
    assert_eq!(
        compute_supersample_halo_pad(&doc, &resolved, None, 1.0),
        240
    );

    effective.visible = false;
    resolved
        .instances
        .get_mut(&OccurrenceId::new("inst/child"))
        .expect("instance exists")
        .effective_node = effective;
    assert_eq!(compute_supersample_halo_pad(&doc, &resolved, None, 1.0), 0);
}

#[test]
fn f194_edge_limit_fallback_when_doubled_width_exceeds_max_render_edge() {
    let doc = AkDesignDocument::default();
    let resolved = ResolvedView::default();
    let budget = RequestMemoryBudget::default();

    let over_w = MAX_RENDER_EDGE / 2 + 1;
    assert_eq!(
        plan_banded_supersample(&doc, &resolved, None, &budget, over_w, 128, 1.0),
        SupersamplePlan::EdgeLimitFallback {
            ss_w: over_w * 2,
            max_edge: MAX_RENDER_EDGE,
        }
    );

    let exact_w = MAX_RENDER_EDGE / 2;
    assert!(matches!(
        plan_banded_supersample(&doc, &resolved, None, &budget, exact_w, 128, 1.0),
        SupersamplePlan::Active { .. }
    ));

    assert_eq!(
        plan_banded_supersample(&doc, &resolved, None, &budget, over_w, 128, 2.5),
        SupersamplePlan::Inactive
    );
}

#[test]
fn f183_chained_bg_blur_siblings_accumulate_and_respect_reverse_z_index() {
    let mut doc = AkDesignDocument::default();
    let mut root = make_rect("root", Vec::new());
    root.kind = NodeKind::Frame;
    let b1 = make_rect("b1", vec![bg_blur(128.0)]);
    let b2 = make_rect("b2", vec![bg_blur(128.0)]);
    root.children = vec![b1.id.clone(), b2.id.clone()];
    doc.nodes.insert(root.id.clone(), root);
    doc.nodes.insert(b1.id.clone(), b1);
    doc.nodes.insert(b2.id.clone(), b2);

    let resolved = ResolvedView::default();
    let budget = RequestMemoryBudget::default();
    assert_eq!(
        compute_supersample_halo_pad(&doc, &resolved, None, 1.0),
        256
    );
    assert!(matches!(
        plan_banded_supersample(&doc, &resolved, None, &budget, 1280, 800, 1.0),
        SupersamplePlan::BudgetFallback { .. }
    ));

    let mut rev_doc = AkDesignDocument::default();
    let mut rev_root = make_rect("rev-root", Vec::new());
    rev_root.kind = NodeKind::Frame;
    let bg = make_rect("bg", vec![bg_blur(128.0)]);
    let lb = make_rect("lb", vec![layer_blur(128.0)]);
    rev_root.children = vec![bg.id.clone(), lb.id.clone()];
    rev_doc.nodes.insert(rev_root.id.clone(), rev_root);
    rev_doc.nodes.insert(bg.id.clone(), bg);
    rev_doc.nodes.insert(lb.id.clone(), lb);
    assert_eq!(
        compute_supersample_halo_pad(&rev_doc, &resolved, None, 1.0),
        128
    );
    rev_doc
        .nodes
        .get_mut(&NodeId::new("rev-root"))
        .expect("rev-root exists")
        .auto_layout = Some(AutoLayout {
        reverse_z_index: true,
        ..AutoLayout::default()
    });
    assert_eq!(
        compute_supersample_halo_pad(&rev_doc, &resolved, None, 1.0),
        256
    );
}

#[test]
fn f183_isolation_boundaries_and_non_bg_siblings_preserve_banded_2x() {
    let resolved = ResolvedView::default();
    let budget = RequestMemoryBudget::default();

    let mut sib_lb_doc = AkDesignDocument::default();
    let mut root = make_rect("lb-root", Vec::new());
    root.kind = NodeKind::Frame;
    let l1 = make_rect("l1", vec![layer_blur(128.0)]);
    let l2 = make_rect("l2", vec![layer_blur(128.0)]);
    let l3 = make_rect("l3", vec![layer_blur(128.0)]);
    root.children = vec![l1.id.clone(), l2.id.clone(), l3.id.clone()];
    sib_lb_doc.nodes.insert(root.id.clone(), root);
    for n in [l1, l2, l3] {
        sib_lb_doc.nodes.insert(n.id.clone(), n);
    }
    assert_eq!(
        compute_supersample_halo_pad(&sib_lb_doc, &resolved, None, 1.0),
        128
    );
    assert!(matches!(
        plan_banded_supersample(&sib_lb_doc, &resolved, None, &budget, 1280, 800, 1.0),
        SupersamplePlan::Active {
            pad: 128,
            multi_band: true,
            ..
        }
    ));

    let mut iso_doc = AkDesignDocument::default();
    let mut outer = make_rect("outer", Vec::new());
    outer.kind = NodeKind::Frame;
    let prev = make_rect("prev", vec![layer_blur(128.0)]);
    let mut group = make_rect("group", Vec::new());
    group.kind = NodeKind::Frame;
    let inner_bg = make_rect("inner-bg", vec![bg_blur(128.0)]);
    group.children = vec![inner_bg.id.clone()];
    outer.children = vec![prev.id.clone(), group.id.clone()];
    for n in [outer, prev, group, inner_bg] {
        iso_doc.nodes.insert(n.id.clone(), n);
    }
    assert_eq!(
        compute_supersample_halo_pad(&iso_doc, &resolved, None, 1.0),
        256
    );
    iso_doc
        .nodes
        .get_mut(&NodeId::new("group"))
        .expect("group exists")
        .blend_mode = BlendMode::Normal;
    assert_eq!(
        compute_supersample_halo_pad(&iso_doc, &resolved, None, 1.0),
        128
    );

    let multi_roots = [
        (OccurrenceId::new("r1"), NodeId::new("r1")),
        (OccurrenceId::new("r2"), NodeId::new("r2")),
    ];
    let mut root_doc = AkDesignDocument::default();
    root_doc
        .nodes
        .insert(NodeId::new("r1"), make_rect("r1", vec![bg_blur(128.0)]));
    root_doc
        .nodes
        .insert(NodeId::new("r2"), make_rect("r2", vec![bg_blur(128.0)]));
    assert_eq!(
        compute_supersample_halo_pad(&root_doc, &resolved, Some(&multi_roots), 1.0),
        256
    );
}
