use super::super::fading_fills::FadingFill;
use super::super::record_boolean::test_support::{command_tags, solid};
use super::super::{
    BooleanExpr, DisplayListBuilder, EffectSource, PackedGradientStop, PaintCmd, PathData,
    ResolvedPaint, StrokeSpec,
};
use super::test_support::{
    MIB, RULE, bg_blur_spec, effect, frame_node, glass_spec, id_of, marked, pixel, prog_spec,
    push_round, record_page, rect_node, render_cpu, solid_fill, tex_spec,
};
use super::*;
use crate::ir::{
    BlendMode, BooleanOp, ColorRgba, EffectKind, ImageScaleMode, MaskKind, NodeId, OccurrenceId,
    StrokeAlign, StrokeCap, StrokeJoin, Transform2D,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::exact::image_levels::QuarterTurns;

#[test]
fn isolate_root_matches_full_picture_on_transparent_ground() {
    let crop = [0.0, 0.0, 80.0, 80.0];
    let budget = RequestMemoryBudget::new(16 * MIB);

    let mut b = DisplayListBuilder::new(crop, None, budget.clone()).unwrap();
    b.page_origin = Some([12.0, 34.0]);
    b.is_bicubic = true;

    let root = b.begin_subtree(Some(crop)).unwrap();
    b.marks.note_node(|| marked("root"));

    let rpath = push_round(&mut b, 70.0, 70.0, 8.0);
    b.push_cmd(solid_fill(rpath, ColorRgba::new(0.2, 0.4, 0.8, 1.0)))
        .unwrap();

    // Glyph run of 2 glyphs.
    let g_start = b.commands.len();
    let g1 = b.push_path(PathData::rect([6.0, 6.0, 14.0, 16.0])).unwrap();
    let g2 = b
        .push_path(PathData::rect([18.0, 6.0, 26.0, 16.0]))
        .unwrap();
    b.push_cmd(solid_fill(g1, ColorRgba::new(1.0, 1.0, 1.0, 1.0)))
        .unwrap();
    b.mark_glyph(g_start).unwrap();
    b.push_cmd(solid_fill(g2, ColorRgba::new(1.0, 1.0, 1.0, 1.0)))
        .unwrap();
    b.mark_glyph(g_start).unwrap();

    // Progressive layer blur.
    let blur_layer = b
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: Some(4.0),
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
    b.mark_progressive_layer_blur(blur_layer, prog_spec(1.0, 4.0))
        .unwrap();
    let bp = b
        .push_path(PathData::rect([30.0, 10.0, 50.0, 30.0]))
        .unwrap();
    b.push_cmd(solid_fill(bp, ColorRgba::new(0.9, 0.2, 0.2, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();

    // Texture layer.
    let tex_layer = b
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
    b.mark_texture_layer(tex_layer, tex_spec(7)).unwrap();
    let tp = b
        .push_path(PathData::rect([10.0, 40.0, 35.0, 65.0]))
        .unwrap();
    b.push_cmd(solid_fill(tp, ColorRgba::new(0.1, 0.8, 0.3, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();

    // Nested alpha mask inside alpha mask.
    b.push_cmd(PaintCmd::PushMaskGroup {
        kind: MaskKind::Alpha,
        vector_mask: None,
    })
    .unwrap();
    b.marks
        .note_mask(|| (OccurrenceId::new("m1"), NodeId::new("m1")));
    b.push_cmd(PaintCmd::PushMaskGroup {
        kind: MaskKind::Alpha,
        vector_mask: None,
    })
    .unwrap();
    b.marks
        .note_mask(|| (OccurrenceId::new("m2"), NodeId::new("m2")));
    let m2p = b
        .push_path(PathData::rect([42.0, 42.0, 68.0, 68.0]))
        .unwrap();
    b.push_cmd(solid_fill(m2p, ColorRgba::new(1.0, 1.0, 1.0, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::BeginMaskContent).unwrap();
    let m1p = b
        .push_path(PathData::rect([45.0, 45.0, 75.0, 75.0]))
        .unwrap();
    b.push_cmd(solid_fill(m1p, ColorRgba::new(1.0, 1.0, 1.0, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();
    b.push_cmd(PaintCmd::BeginMaskContent).unwrap();
    let masked_fill = b
        .push_path(PathData::rect([40.0, 40.0, 75.0, 75.0]))
        .unwrap();
    b.push_cmd(solid_fill(masked_fill, ColorRgba::new(1.0, 0.9, 0.1, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();

    b.end_subtree(root).unwrap();
    let full_list = b.finish();

    let Isolated::List(iso_list) = full_list.isolate(ProvenanceId(0), &budget).unwrap() else {
        panic!("expected isolated list for root");
    };
    assert_eq!(iso_list.crop_bounds, full_list.crop_bounds);
    assert_eq!(iso_list.page_origin, Some([12.0, 34.0]));
    assert!(iso_list.is_bicubic);
    assert!(iso_list.background.is_none());
    assert!(iso_list.underlay.is_none());

    let full_img = render_cpu(full_list);
    let iso_img = render_cpu(*iso_list);
    assert_eq!(
        (full_img.width, full_img.height),
        (iso_img.width, iso_img.height)
    );
    assert_eq!(full_img.pixels, iso_img.pixels);
}

#[test]
fn isolate_keeps_ancestor_clips_and_masks_without_ancestor_opacity_blend_or_effects() {
    let crop = [0.0, 0.0, 60.0, 60.0];
    let mut parent = frame_node("parent", [0.0, 0.0, 40.0, 40.0], &["mask", "child"]);
    parent.clips_content = true;
    parent.opacity = 0.35;
    parent.blend_mode = BlendMode::Multiply;
    parent.fills = vec![solid(0.2)];
    parent.effects = vec![effect(EffectKind::DropShadow {
        color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
        offset_x: 4.0,
        offset_y: 4.0,
        radius: 6.0,
        spread: 0.0,
        show_shadow_behind_node: true,
    })];

    let mut mask = rect_node(
        "mask",
        [10.0, 10.0, 50.0, 50.0],
        ColorRgba::new(1.0, 1.0, 1.0, 1.0),
    );
    mask.is_mask = true;
    mask.mask_kind = Some(MaskKind::Alpha);
    let child = rect_node(
        "child",
        [0.0, 0.0, 60.0, 60.0],
        ColorRgba::new(0.0, 1.0, 0.0, 1.0),
    );

    let list = record_page(vec![parent, mask, child], crop);
    let budget = RequestMemoryBudget::new(8 * MIB);
    let Isolated::List(iso) = list.isolate(id_of(&list, "child"), &budget).unwrap() else {
        panic!("expected isolated list");
    };
    let img = render_cpu(*iso);
    // Inside clip [0..40] and mask [10..60]: full green, ancestor opacity 0.35 dropped.
    assert_eq!(pixel(&img, 20, 20), [0, 255, 0, 255]);
    assert_eq!(pixel(&img, 5, 5), [0, 0, 0, 0]);
    assert_eq!(pixel(&img, 45, 45), [0, 0, 0, 0]);
}

#[test]
fn isolate_remaps_all_indices_and_side_tables() {
    let crop = [0.0, 0.0, 100.0, 100.0];
    let budget = RequestMemoryBudget::new(8 * MIB);
    let mut b = DisplayListBuilder::new(
        crop,
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget.clone(),
    )
    .unwrap();
    b.page_origin = Some([5.0, 7.0]);
    b.is_bicubic = true;
    b.set_underlay(
        DisplayListBuilder::new(crop, None, budget.clone())
            .unwrap()
            .finish(),
    );

    // Prefix commands/paths/booleans/stops so every index inside target shifts.
    let p0 = b.push_path(PathData::rect([0.0, 0.0, 2.0, 2.0])).unwrap();
    let _p1 = b.push_path(PathData::rect([0.0, 0.0, 3.0, 3.0])).unwrap();
    let _s0 = b
        .push_stops(vec![
            PackedGradientStop {
                position: 0.0,
                color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            },
            PackedGradientStop {
                position: 1.0,
                color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
            },
        ])
        .unwrap();
    let _b0 = b
        .push_boolean(BooleanExpr::Leaf {
            path: p0,
            fill_rule: RULE,
            transform: Transform2D::identity(),
        })
        .unwrap();
    let other = b.begin_subtree(None).unwrap();
    b.marks.note_node(|| marked("other"));
    b.push_cmd(solid_fill(p0, ColorRgba::new(0.5, 0.5, 0.5, 1.0)))
        .unwrap();
    b.end_subtree(other).unwrap();

    // Mask scope with a glyph run inside its source.
    b.push_cmd(PaintCmd::PushMaskGroup {
        kind: MaskKind::Alpha,
        vector_mask: None,
    })
    .unwrap();
    b.marks
        .note_mask(|| (OccurrenceId::new("m"), NodeId::new("m")));
    let mg_start = b.commands.len();
    let mg_path = b.push_path(PathData::rect([0.0, 0.0, 50.0, 50.0])).unwrap();
    b.push_cmd(solid_fill(mg_path, ColorRgba::new(1.0, 1.0, 1.0, 1.0)))
        .unwrap();
    b.mark_glyph(mg_start).unwrap();
    b.push_cmd(PaintCmd::BeginMaskContent).unwrap();

    // Target node exercising every remapped index, arena, effect slot, and side table.
    let target = b.begin_subtree(None).unwrap();
    b.marks.note_node(|| marked("target"));

    let nested = b.begin_subtree(None).unwrap();
    b.marks.note_node(|| marked("nested"));
    let round_p = push_round(&mut b, 20.0, 20.0, 4.0);
    let grad_stops = b
        .push_stops(vec![
            PackedGradientStop {
                position: 0.0,
                color: ColorRgba::new(1.0, 0.0, 0.0, 1.0),
            },
            PackedGradientStop {
                position: 1.0,
                color: ColorRgba::new(0.0, 0.0, 1.0, 0.0),
            },
        ])
        .unwrap();
    let grad_paint = ResolvedPaint::LinearGradient {
        stops: grad_stops,
        transform: Transform2D::identity(),
    };
    b.set_fading_fill(
        round_p,
        FadingFill {
            paints: vec![(grad_paint.clone(), 1.0)],
            node_size: [20.0, 20.0],
            node_transform: Transform2D::identity(),
        },
    )
    .unwrap();
    b.push_cmd(PaintCmd::FillPath {
        path: round_p,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [20.0, 20.0],
        paint: grad_paint,
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b.end_subtree(nested).unwrap();

    let leaf_a = b.push_path(PathData::rect([2.0, 2.0, 10.0, 10.0])).unwrap();
    let leaf_b = b.push_path(PathData::rect([6.0, 6.0, 14.0, 14.0])).unwrap();
    let bool_id = b
        .push_boolean(BooleanExpr::Combine {
            op: BooleanOp::Union,
            children: vec![
                BooleanExpr::Leaf {
                    path: leaf_a,
                    fill_rule: RULE,
                    transform: Transform2D::identity(),
                },
                BooleanExpr::Leaf {
                    path: leaf_b,
                    fill_rule: RULE,
                    transform: Transform2D::identity(),
                },
            ],
        })
        .unwrap();
    b.push_cmd(PaintCmd::FillBoolean {
        bool_id,
        transform: Transform2D::identity(),
        node_size: [20.0, 20.0],
        paint: ResolvedPaint::Solid(ColorRgba::new(0.3, 0.6, 0.9, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();

    let layer_idx = b
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 0.9,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: Some(5.0),
            bg_blurs: vec![
                bg_blur_spec(leaf_a, Some(EffectSource::Boolean(bool_id))),
                bg_blur_spec(leaf_b, None),
            ],
            bounds_hint: None,
        })
        .unwrap();
    let (p_layer, p_bg0, p_bg1, t_layer) = (
        prog_spec(1.0, 5.0),
        prog_spec(0.0, 3.0),
        prog_spec(2.0, 6.0),
        tex_spec(42),
    );
    b.mark_progressive_layer_blur(layer_idx, p_layer).unwrap();
    b.mark_progressive_bg_blur(layer_idx, 0, p_bg0).unwrap();
    b.mark_progressive_bg_blur(layer_idx, 1, p_bg1).unwrap();
    b.mark_texture_layer(layer_idx, t_layer).unwrap();

    b.push_cmd(PaintCmd::FillPath {
        path: leaf_a,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [8.0, 8.0],
        paint: ResolvedPaint::Image {
            asset_hash: "abc".to_owned(),
            node_id: "target".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            turns: QuarterTurns::default(),
            filters: None,
            is_video_poster: false,
            is_direct: true,
        },
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b.push_cmd(PaintCmd::Glass {
        spec: glass_spec(leaf_b),
        opacity: 1.0,
    })
    .unwrap();
    let bg_cmd = b
        .push_cmd(PaintCmd::BackgroundBlur {
            spec: bg_blur_spec(leaf_a, None),
            opacity: 1.0,
        })
        .unwrap();
    let p_bg_standalone = prog_spec(0.5, 2.5);
    b.mark_progressive_bg_blur(bg_cmd, 0, p_bg_standalone)
        .unwrap();
    b.push_cmd(PaintCmd::DropShadow {
        source: EffectSource::SpreadPath {
            path: leaf_a,
            spread_path: leaf_b,
            fill_rule: RULE,
            transform: Transform2D::identity(),
        },
        color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
        offset: [1.0, 2.0],
        radius: 3.0,
        spread: 1.0,
        show_behind_node: true,
        blend_mode: BlendMode::Normal,
        is_layered: false,
    })
    .unwrap();

    let tg_start = b.commands.len();
    b.push_cmd(solid_fill(leaf_a, ColorRgba::new(0.2, 0.2, 0.2, 1.0)))
        .unwrap();
    b.mark_glyph(tg_start).unwrap();
    b.push_cmd(solid_fill(leaf_b, ColorRgba::new(0.2, 0.2, 0.2, 1.0)))
        .unwrap();
    b.mark_glyph(tg_start).unwrap();

    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    b.end_subtree(target).unwrap();
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();

    let list = b.finish();
    let Isolated::List(iso) = list.isolate(id_of(&list, "target"), &budget).unwrap() else {
        panic!("expected isolated list");
    };

    assert!(iso.background.is_none() && iso.underlay.is_none());
    assert_eq!(iso.page_origin, Some([5.0, 7.0]));
    assert!(iso.is_bicubic);

    for (idx, cmd) in iso.commands.iter().enumerate() {
        if let PaintCmd::BeginSubtree { end_index, .. } = cmd {
            assert!((*end_index as usize) > idx);
            assert_eq!(iso.commands[*end_index as usize], PaintCmd::EndSubtree);
        }
    }

    assert_eq!(iso.glyph_runs().len(), 2);
    assert_eq!(iso.glyph_runs()[0].commands().len(), 1);
    assert_eq!(iso.glyph_runs()[1].commands().len(), 2);

    let new_layer = iso
        .commands
        .iter()
        .position(|c| matches!(c, PaintCmd::PushIsolatedLayer { .. }))
        .unwrap();
    assert_ne!(new_layer, layer_idx);
    assert_eq!(iso.progressive_layer_blur(new_layer), Some(p_layer));
    assert_eq!(iso.progressive_bg_blur(new_layer, 0), Some(p_bg0));
    assert_eq!(iso.progressive_bg_blur(new_layer, 1), Some(p_bg1));
    assert_eq!(iso.texture_layer(new_layer), Some(t_layer));

    let new_bg = iso
        .commands
        .iter()
        .position(|c| matches!(c, PaintCmd::BackgroundBlur { .. }))
        .unwrap();
    assert_ne!(new_bg, bg_cmd);
    assert_eq!(iso.progressive_bg_blur(new_bg, 0), Some(p_bg_standalone));

    let (gp, gs) = iso
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCmd::FillPath {
                path,
                paint: ResolvedPaint::LinearGradient { stops, .. },
                ..
            } => Some((*path, *stops)),
            _ => None,
        })
        .unwrap();
    assert!(iso.rounded_rect(gp).is_some());
    assert_eq!(iso.stops(gs).len(), 2);
    let ResolvedPaint::LinearGradient { stops: fs, .. } = iso.fading_fill(gp).unwrap().paints[0].0
    else {
        panic!("expected gradient fading fill");
    };
    assert_eq!(iso.stops(fs).len(), 2);
    assert!(iso.commands.iter().any(|c| matches!(
        c,
        PaintCmd::FillPath {
            paint: ResolvedPaint::Image {
                is_direct: true,
                ..
            },
            ..
        }
    )));

    if let PaintCmd::PushIsolatedLayer { bg_blurs, .. } = &iso.commands[new_layer] {
        let Some(EffectSource::Boolean(cut_bool)) = bg_blurs[0].cut else {
            panic!("expected boolean cut");
        };
        let BooleanExpr::Combine { children, .. } = iso.boolean(cut_bool).unwrap() else {
            panic!("expected combine boolean");
        };
        assert_eq!(children.len(), 2);
        for child in children {
            let BooleanExpr::Leaf { path, .. } = child else {
                panic!("expected leaf");
            };
            assert!(iso.path(*path).is_some());
        }
    }
}

#[test]
fn isolate_inlined_child_returns_typed_no_picture_result() {
    let mut root = frame_node("root", [10.0, 10.0, 40.0, 40.0], &["dot"]);
    root.effects = vec![effect(EffectKind::LayerBlur { radius: 8.0 })];
    let dot = rect_node(
        "dot",
        [5.0, 5.0, 10.0, 10.0],
        ColorRgba::new(1.0, 0.0, 0.0, 1.0),
    );
    let list = record_page(vec![root, dot], [0.0, 0.0, 60.0, 60.0]);

    let budget = RequestMemoryBudget::new(8 * MIB);
    assert!(matches!(
        list.isolate(id_of(&list, "dot"), &budget).unwrap(),
        Isolated::InlinedChild
    ));
    assert!(matches!(
        list.isolate(id_of(&list, "root"), &budget).unwrap(),
        Isolated::List(_)
    ));
}

#[test]
fn isolate_mask_drawer_uses_clip_around_mask_group() {
    let mut outer = frame_node("outer", [0.0, 0.0, 60.0, 60.0], &["m", "b"]);
    outer.clips_content = true;
    let mut mask = frame_node("m", [10.0, 10.0, 40.0, 40.0], &["m_child"]);
    mask.clips_content = true;
    mask.is_mask = true;
    mask.mask_kind = Some(MaskKind::Alpha);
    mask.fills = vec![solid(1.0)];
    let m_child = rect_node(
        "m_child",
        [0.0, 0.0, 20.0, 20.0],
        ColorRgba::new(0.0, 0.0, 1.0, 1.0),
    );
    let b_node = rect_node(
        "b",
        [0.0, 0.0, 50.0, 50.0],
        ColorRgba::new(1.0, 0.0, 0.0, 1.0),
    );

    let list = record_page(vec![outer, mask, m_child, b_node], [0.0, 0.0, 60.0, 60.0]);
    let budget = RequestMemoryBudget::new(8 * MIB);

    let Isolated::List(iso_m) = list.isolate(id_of(&list, "m"), &budget).unwrap() else {
        panic!("expected list for mask node");
    };
    let tags_m = command_tags(&iso_m);
    assert_eq!(
        (tags_m.first(), tags_m.last()),
        (Some(&"clip"), Some(&"unclip"))
    );
    assert!(!tags_m.contains(&"mask"));

    let Isolated::List(iso_mc) = list.isolate(id_of(&list, "m_child"), &budget).unwrap() else {
        panic!("expected list for mask child");
    };
    let tags_mc = command_tags(&iso_mc);
    assert_eq!(&tags_mc[..2], &["clip", "clip"]);
    assert_eq!(&tags_mc[tags_mc.len() - 2..], &["unclip", "unclip"]);
    assert!(!tags_mc.contains(&"mask"));

    let Isolated::List(iso_b) = list.isolate(id_of(&list, "b"), &budget).unwrap() else {
        panic!("expected list for masked sibling");
    };
    let tags_b = command_tags(&iso_b);
    assert_eq!(tags_b.first(), Some(&"clip"));
    assert!(tags_b.contains(&"mask"));
    assert_eq!(&tags_b[tags_b.len() - 2..], &["unmask", "unclip"]);
}

#[test]
fn isolate_rejects_invalid_provenance_id() {
    let budget = RequestMemoryBudget::new(MIB);
    let empty = DisplayListBuilder::new([0.0, 0.0, 10.0, 10.0], None, budget.clone())
        .unwrap()
        .finish();
    assert!(empty.isolate(ProvenanceId(0), &budget).is_err());

    let list = record_page(
        vec![rect_node(
            "r",
            [0.0, 0.0, 10.0, 10.0],
            ColorRgba::new(1.0, 0.0, 0.0, 1.0),
        )],
        [0.0, 0.0, 20.0, 20.0],
    );
    assert!(list.isolate(ProvenanceId(99), &budget).is_err());
}

#[test]
fn isolate_preserves_stroke_spec_and_booleans() {
    let budget = RequestMemoryBudget::new(8 * MIB);
    let mut b = DisplayListBuilder::new([0.0, 0.0, 40.0, 40.0], None, budget.clone()).unwrap();
    let root = b.begin_subtree(None).unwrap();
    b.marks.note_node(|| marked("root"));
    let p = b.push_path(PathData::rect([5.0, 5.0, 25.0, 25.0])).unwrap();
    let stroke = StrokeSpec {
        weight: 2.0,
        align: StrokeAlign::Center,
        cap: StrokeCap::Round,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        dash_pattern: vec![4.0, 2.0],
        dash_offset: 1.0,
        ring: None,
        open_shape: false,
        svg_hairline_compat: false,
    };
    b.push_cmd(PaintCmd::StrokePath {
        path: p,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [20.0, 20.0],
        stroke: stroke.clone(),
        paint: ResolvedPaint::Solid(ColorRgba::new(1.0, 0.0, 0.0, 1.0)),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    })
    .unwrap();
    b.end_subtree(root).unwrap();
    let list = b.finish();

    let Isolated::List(iso) = list.isolate(ProvenanceId(0), &budget).unwrap() else {
        panic!("expected list");
    };
    let found = iso.commands.iter().find_map(|c| match c {
        PaintCmd::StrokePath { stroke, .. } => Some(stroke.clone()),
        _ => None,
    });
    assert_eq!(found, Some(stroke));
}

#[test]
fn isolate_behind_backdrop_dependent_mask_returns_typed_unavailable() {
    let mut parent = frame_node("parent", [0.0, 0.0, 60.0, 60.0], &["mask", "child"]);
    parent.clips_content = true;
    let mut mask = rect_node(
        "mask",
        [10.0, 10.0, 30.0, 30.0],
        ColorRgba::new(0.0, 0.0, 0.0, 0.5),
    );
    mask.is_mask = true;
    mask.mask_kind = Some(MaskKind::Luminance);
    mask.effects = vec![effect(EffectKind::BackgroundBlur { radius: 8.0 })];
    let child = rect_node(
        "child",
        [10.0, 10.0, 30.0, 30.0],
        ColorRgba::new(1.0, 0.0, 0.0, 1.0),
    );
    let list = record_page(vec![parent, mask, child], [0.0, 0.0, 60.0, 60.0]);
    let budget = RequestMemoryBudget::new(8 * MIB);

    assert!(matches!(
        list.isolate(id_of(&list, "child"), &budget).unwrap(),
        Isolated::BackdropDependentMask
    ));
    assert!(matches!(
        list.isolate(id_of(&list, "mask"), &budget).unwrap(),
        Isolated::List(_)
    ));
}
