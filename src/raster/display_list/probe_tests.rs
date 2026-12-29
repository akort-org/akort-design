use super::super::provenance::{MarkedNode, NodeFacts};
use super::super::record_boolean::test_support::command_tags;
use super::super::record_scene::blurred_rect_outline;
use super::super::{
    BooleanExpr, DisplayListBuilder, EffectSource, InlineImage, NoiseSpec, PackedGradientStop,
    PaintCmd, PathData, ResolvedPaint, StrokeSpec,
};
use super::test_support::{
    MIB, RULE, bg_blur_spec, effect, frame_node, glass_spec, pixel, prog_spec, push_round,
    record_page, rect_node, render_cpu, solid_fill, tex_spec, translate,
};
use super::*;
use crate::ir::{
    BlendMode, BooleanOp, ColorRgba, CornerRadii, EffectKind, ImageScaleMode, MaskKind, NodeId,
    OccurrenceId, StrokeAlign, StrokeCap, StrokeJoin, Transform2D,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::exact::image_levels::QuarterTurns;
use crate::raster::exact::noise_field::NoiseKind;

const CANVAS: [f32; 4] = [0.0, 0.0, 40.0, 40.0];

fn stroke_spec() -> StrokeSpec {
    StrokeSpec {
        weight: 2.0,
        align: StrokeAlign::Center,
        cap: StrokeCap::None,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        dash_pattern: vec![3.0, 1.0],
        dash_offset: 0.0,
        ring: None,
        open_shape: false,
        svg_hairline_compat: false,
    }
}

#[test]
fn probe_command_replaces_paint_opacity_and_blend_with_opaque_white() {
    let budget = RequestMemoryBudget::new(8 * MIB);
    let mut b = DisplayListBuilder::new(CANVAS, None, budget.clone()).unwrap();
    let rpath = push_round(&mut b, 20.0, 20.0, 5.0);
    let stops = b
        .push_stops(vec![
            PackedGradientStop {
                position: 0.0,
                color: ColorRgba::new(1.0, 0.0, 0.0, 0.0),
            },
            PackedGradientStop {
                position: 1.0,
                color: ColorRgba::new(0.0, 0.0, 1.0, 0.0),
            },
        ])
        .unwrap();
    let bool_id = b
        .push_boolean(BooleanExpr::Combine {
            op: BooleanOp::Union,
            children: vec![BooleanExpr::Leaf {
                path: rpath,
                fill_rule: RULE,
                transform: Transform2D::identity(),
            }],
        })
        .unwrap();

    b.push_cmd(PaintCmd::FillPath {
        path: rpath,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [20.0, 20.0],
        paint: ResolvedPaint::LinearGradient {
            stops,
            transform: Transform2D::identity(),
        },
        blend_mode: BlendMode::Multiply,
        opacity: 0.1,
    })
    .unwrap();
    b.push_cmd(PaintCmd::StrokePath {
        path: rpath,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: [20.0, 20.0],
        stroke: stroke_spec(),
        paint: ResolvedPaint::Image {
            asset_hash: "missing".to_owned(),
            node_id: "n".to_owned(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            turns: QuarterTurns::default(),
            filters: None,
            is_video_poster: false,
            is_direct: false,
        },
        blend_mode: BlendMode::Screen,
        opacity: 0.2,
    })
    .unwrap();
    b.push_cmd(PaintCmd::FillBoolean {
        bool_id,
        transform: Transform2D::identity(),
        node_size: [20.0, 20.0],
        paint: ResolvedPaint::Solid(ColorRgba::new(0.0, 0.0, 0.0, 0.0)),
        blend_mode: BlendMode::Overlay,
        opacity: 0.05,
    })
    .unwrap();
    b.push_cmd(PaintCmd::StrokeBoolean {
        bool_id,
        transform: Transform2D::identity(),
        node_size: [20.0, 20.0],
        weight: 2.0,
        align: StrokeAlign::Outside,
        paint: ResolvedPaint::Solid(ColorRgba::new(0.0, 0.0, 0.0, 0.0)),
        blend_mode: BlendMode::Darken,
        opacity: 0.3,
    })
    .unwrap();
    b.push_cmd(PaintCmd::DrawInlineImage {
        image: InlineImage::new(2, 2, vec![0; 16]).unwrap(),
        transform: translate(4.0, 6.0),
        node_size: [10.0, 8.0],
        blend_mode: BlendMode::Multiply,
        opacity: 0.1,
    })
    .unwrap();
    b.push_cmd(PaintCmd::DrawSvgIcon {
        tinted_svg: "<svg xmlns='http://www.w3.org/2000/svg' width='10' height='10'><rect width='10' height='10' fill='#fff'/></svg>".to_owned(),
        transform: Transform2D::identity(),
        svg_size: [10.0, 10.0],
        node_size: [10.0, 10.0],
    })
    .unwrap();

    let list = b.finish();

    let ProbeOutcome::List(p0) = list.probe(Probe::Command(0), &budget).unwrap() else {
        panic!("expected List for FillPath");
    };
    let [
        PaintCmd::FillPath {
            path,
            paint,
            blend_mode,
            opacity,
            ..
        },
    ] = p0.commands.as_slice()
    else {
        panic!("unexpected commands: {:?}", p0.commands);
    };
    assert_eq!(
        (paint, *blend_mode, *opacity),
        (&OPAQUE_WHITE, BlendMode::Normal, 1.0)
    );
    assert!(p0.rounded_rect(*path).is_some());

    let ProbeOutcome::List(p1) = list.probe(Probe::Command(1), &budget).unwrap() else {
        panic!("expected List for StrokePath");
    };
    assert!(matches!(
        p1.commands.as_slice(),
        [PaintCmd::StrokePath {
            paint: OPAQUE_WHITE,
            blend_mode: BlendMode::Normal,
            opacity,
            ..
        }] if *opacity == 1.0
    ));

    for cmd_idx in [2u32, 3] {
        let ProbeOutcome::List(pb) = list.probe(Probe::Command(cmd_idx), &budget).unwrap() else {
            panic!("expected List for boolean cmd {cmd_idx}");
        };
        assert_eq!((pb.commands.len(), pb.booleans.len()), (1, 1));
    }

    let ProbeOutcome::List(p4) = list.probe(Probe::Command(4), &budget).unwrap() else {
        panic!("expected List for DrawInlineImage");
    };
    let img4 = render_cpu(*p4);
    assert_eq!(pixel(&img4, 8, 10), [255, 255, 255, 255]);
    assert_eq!(pixel(&img4, 1, 1), [0, 0, 0, 0]);

    let ProbeOutcome::List(p5) = list.probe(Probe::Command(5), &budget).unwrap() else {
        panic!("expected List for DrawSvgIcon");
    };
    assert!(matches!(
        p5.commands.as_slice(),
        [PaintCmd::DrawSvgIcon { .. }]
    ));
}

#[test]
fn probe_command_returns_no_surface_for_non_surface_commands() {
    let budget = RequestMemoryBudget::new(8 * MIB);
    let mut b = DisplayListBuilder::new(CANVAS, None, budget.clone()).unwrap();
    let p = b.push_path(PathData::rect([0.0, 0.0, 20.0, 20.0])).unwrap();
    let root = b.begin_subtree(None).unwrap();
    for cmd in [
        PaintCmd::PushClip {
            path: p,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            inverted: false,
        },
        PaintCmd::PushIsolatedLayer {
            opacity: 0.5,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: Vec::new(),
            bounds_hint: None,
        },
        PaintCmd::PushPassThroughLayer {
            opacity: 0.5,
            roi_scene_bounds: None,
        },
        PaintCmd::PushMaskGroup {
            kind: MaskKind::Alpha,
            vector_mask: None,
        },
        PaintCmd::BeginMaskContent,
        PaintCmd::BackgroundBlur {
            spec: bg_blur_spec(p, None),
            opacity: 1.0,
        },
        PaintCmd::Glass {
            spec: glass_spec(p),
            opacity: 1.0,
        },
        PaintCmd::ApplyNoise {
            spec: NoiseSpec {
                kind: NoiseKind::Monotone,
                transform: Transform2D::identity(),
                node_size: [20.0, 20.0],
                noise_size: [4.0, 4.0],
                density: 0.5,
                color: ColorRgba::new(1.0, 1.0, 1.0, 1.0),
                secondary_color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
                opacity: 0.5,
                blend_mode: BlendMode::Normal,
                seed: 1,
            },
        },
        PaintCmd::DropShadow {
            source: EffectSource::Path {
                path: p,
                fill_rule: RULE,
                transform: Transform2D::identity(),
            },
            color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            offset: [3.0, 3.0],
            radius: 4.0,
            spread: 0.0,
            show_behind_node: false,
            blend_mode: BlendMode::Normal,
            is_layered: false,
        },
        PaintCmd::InnerShadow {
            source: EffectSource::Path {
                path: p,
                fill_rule: RULE,
                transform: Transform2D::identity(),
            },
            color: ColorRgba::new(0.0, 0.0, 0.0, 1.0),
            offset: [0.0, 1.0],
            radius: 2.0,
            spread: 0.0,
            blend_mode: BlendMode::Normal,
        },
        PaintCmd::PopMaskGroup,
        PaintCmd::PopPassThroughLayer,
        PaintCmd::PopIsolatedLayer,
        PaintCmd::PopClip,
    ] {
        b.push_cmd(cmd).unwrap();
    }
    b.end_subtree(root).unwrap();
    let list = b.finish();

    for idx in 0..list.commands.len() as u32 {
        assert!(
            matches!(
                list.probe(Probe::Command(idx), &budget).unwrap(),
                ProbeOutcome::NoSurface
            ),
            "command {idx} ({:?}) should have NoSurface",
            list.commands[idx as usize]
        );
    }
}

#[test]
fn probe_command_closed_form_blurred_rect_and_inlined_child_give_sharp_outline() {
    let budget = RequestMemoryBudget::new(8 * MIB);

    let mut blurred = rect_node(
        "r",
        [10.0, 10.0, 20.0, 16.0],
        ColorRgba::new(1.0, 0.0, 0.0, 0.5),
    );
    blurred.corner_radii = CornerRadii::uniform(4.0);
    blurred.effects = vec![effect(EffectKind::LayerBlur { radius: 8.0 })];
    let list = record_page(vec![blurred], CANVAS);
    let shadow_idx = (0..list.commands.len())
        .find(|&at| blurred_rect_outline(&list.commands, at).is_some())
        .expect("closed-form blurred rect");
    let ProbeOutcome::List(probe_list) = list
        .probe(Probe::Command(shadow_idx as u32), &budget)
        .unwrap()
    else {
        panic!("closed-form blur must probe as List");
    };
    let img = render_cpu(*probe_list);
    assert_eq!(pixel(&img, 20, 18), [255, 255, 255, 255]);
    assert_eq!(pixel(&img, 4, 4), [0, 0, 0, 0]);

    let mut parent = frame_node("parent", [5.0, 5.0, 30.0, 30.0], &["dot"]);
    parent.effects = vec![effect(EffectKind::LayerBlur { radius: 8.0 })];
    let dot = rect_node(
        "dot",
        [5.0, 5.0, 10.0, 10.0],
        ColorRgba::new(0.0, 1.0, 0.0, 1.0),
    );
    let list = record_page(vec![parent, dot], CANVAS);
    let shadow_idx = (0..list.commands.len())
        .find(|&at| blurred_rect_outline(&list.commands, at).is_some())
        .expect("closed-form inlined child");
    let ProbeOutcome::List(probe_list) = list
        .probe(Probe::Command(shadow_idx as u32), &budget)
        .unwrap()
    else {
        panic!("closed-form inlined child must probe as List");
    };
    let img = render_cpu(*probe_list);
    assert_eq!(pixel(&img, 15, 15), [255, 255, 255, 255]);
    assert_eq!(pixel(&img, 7, 7), [0, 0, 0, 0]);
}

#[test]
fn probe_box_covers_node_rect_under_transform() {
    let budget = RequestMemoryBudget::new(8 * MIB);
    let mut b = DisplayListBuilder::new(CANVAS, None, budget.clone()).unwrap();
    for (name, ts, size) in [
        ("box", translate(10.0, 12.0), [15.0, 10.0]),
        ("zero", Transform2D::identity(), [0.0, 10.0]),
    ] {
        let s = b.begin_subtree(None).unwrap();
        b.marks.note_node(|| MarkedNode {
            facts: NodeFacts::new((OccurrenceId::new(name), NodeId::new(name)), ts, size),
            details: None,
        });
        b.end_subtree(s).unwrap();
    }
    let list = b.finish();

    let ProbeOutcome::List(probe) = list.probe(Probe::Box(ProvenanceId(0)), &budget).unwrap()
    else {
        panic!("expected List for non-empty box");
    };
    let img = render_cpu(*probe);
    assert_eq!(pixel(&img, 17, 17), [255, 255, 255, 255]);
    assert_eq!(pixel(&img, 5, 5), [0, 0, 0, 0]);
    assert!(matches!(
        list.probe(Probe::Box(ProvenanceId(1)), &budget).unwrap(),
        ProbeOutcome::NoSurface
    ));
}

#[test]
fn probe_scope_handles_clips_inverted_clips_vector_alpha_and_luminance_masks() {
    let budget = RequestMemoryBudget::new(8 * MIB);
    let mut b = DisplayListBuilder::new(CANVAS, None, budget.clone()).unwrap();
    let hole = b
        .push_path(PathData::rect([10.0, 10.0, 30.0, 30.0]))
        .unwrap();
    let black = ColorRgba::new(0.0, 0.0, 0.0, 1.0);

    for cmd in [
        PaintCmd::PushClip {
            path: hole,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            inverted: false,
        },
        PaintCmd::PopClip,
        PaintCmd::PushClip {
            path: hole,
            fill_rule: RULE,
            transform: Transform2D::identity(),
            inverted: true,
        },
        PaintCmd::PopClip,
        PaintCmd::PushMaskGroup {
            kind: MaskKind::Vector,
            vector_mask: Some((hole, RULE, Transform2D::identity())),
        },
        PaintCmd::BeginMaskContent,
        PaintCmd::PopMaskGroup,
        PaintCmd::PushMaskGroup {
            kind: MaskKind::Alpha,
            vector_mask: None,
        },
        solid_fill(hole, black),
        PaintCmd::BeginMaskContent,
        PaintCmd::Glass {
            spec: glass_spec(hole),
            opacity: 1.0,
        },
        PaintCmd::PopMaskGroup,
        PaintCmd::PushMaskGroup {
            kind: MaskKind::Luminance,
            vector_mask: None,
        },
        solid_fill(hole, black),
        PaintCmd::BeginMaskContent,
        PaintCmd::PopMaskGroup,
    ] {
        b.push_cmd(cmd).unwrap();
    }
    let list = b.finish();
    assert_eq!(list.clip_scopes().len(), 5);

    let probe_scope = |id| {
        let ProbeOutcome::List(p) = list
            .probe(
                Probe::Scope {
                    scope: ClipScopeId(id),
                    canvas: CANVAS,
                },
                &budget,
            )
            .unwrap()
        else {
            panic!("scope {id} expected standalone List");
        };
        *p
    };

    let img0 = render_cpu(probe_scope(0));
    assert_eq!(
        (pixel(&img0, 20, 20), pixel(&img0, 5, 5)),
        ([255; 4], [0; 4])
    );

    let img1 = render_cpu(probe_scope(1));
    assert_eq!(
        (pixel(&img1, 20, 20), pixel(&img1, 5, 5)),
        ([0; 4], [255; 4])
    );

    let p2 = probe_scope(2);
    assert_eq!(command_tags(&p2), ["mask", "masked", "fill", "unmask"]);
    let img2 = render_cpu(p2);
    assert_eq!(
        (pixel(&img2, 20, 20), pixel(&img2, 5, 5)),
        ([255; 4], [0; 4])
    );

    // Alpha mask with Glass only in content still probes standalone.
    let img3 = render_cpu(probe_scope(3));
    assert_eq!(
        (pixel(&img3, 20, 20), pixel(&img3, 5, 5)),
        ([255; 4], [0; 4])
    );

    // Luminance mask with black fill lets nothing through.
    let img4 = render_cpu(probe_scope(4));
    assert_eq!(pixel(&img4, 20, 20), [0; 4]);
}

#[test]
fn probe_scope_reports_backdrop_mask_directly_and_through_nested_scopes() {
    let budget = RequestMemoryBudget::new(8 * MIB);
    let mut b = DisplayListBuilder::new(CANVAS, None, budget.clone()).unwrap();
    let rect = b.push_path(PathData::rect([0.0, 0.0, 20.0, 20.0])).unwrap();

    b.push_cmd(solid_fill(rect, ColorRgba::new(0.2, 0.4, 0.6, 1.0)))
        .unwrap();

    // Scope 0: direct Glass in mask source.
    b.push_cmd(PaintCmd::PushMaskGroup {
        kind: MaskKind::Alpha,
        vector_mask: None,
    })
    .unwrap();
    b.push_cmd(PaintCmd::Glass {
        spec: glass_spec(rect),
        opacity: 1.0,
    })
    .unwrap();
    let content0 = b.push_cmd(PaintCmd::BeginMaskContent).unwrap() as u32;
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();

    // Scope 1: direct BackgroundBlur in mask source.
    b.push_cmd(PaintCmd::PushMaskGroup {
        kind: MaskKind::Luminance,
        vector_mask: None,
    })
    .unwrap();
    b.push_cmd(PaintCmd::BackgroundBlur {
        spec: bg_blur_spec(rect, None),
        opacity: 1.0,
    })
    .unwrap();
    let content1 = b.push_cmd(PaintCmd::BeginMaskContent).unwrap() as u32;
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();

    // Scope 2: PushIsolatedLayer carrying bg_blurs inside mask source.
    b.push_cmd(PaintCmd::PushMaskGroup {
        kind: MaskKind::Alpha,
        vector_mask: None,
    })
    .unwrap();
    b.push_cmd(PaintCmd::PushIsolatedLayer {
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        layer_blur_radius: None,
        bg_blurs: vec![bg_blur_spec(rect, None)],
        bounds_hint: None,
    })
    .unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    let content2 = b.push_cmd(PaintCmd::BeginMaskContent).unwrap() as u32;
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();

    // Scope 3 (outer mask) containing Scope 4 (clip) and Scope 5 (inner mask with Glass in content).
    b.push_cmd(PaintCmd::PushMaskGroup {
        kind: MaskKind::Alpha,
        vector_mask: None,
    })
    .unwrap();
    b.push_cmd(PaintCmd::PushClip {
        path: rect,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        inverted: false,
    })
    .unwrap();
    b.push_cmd(PaintCmd::PushMaskGroup {
        kind: MaskKind::Alpha,
        vector_mask: None,
    })
    .unwrap();
    b.push_cmd(solid_fill(rect, ColorRgba::new(1.0, 1.0, 1.0, 1.0)))
        .unwrap();
    b.push_cmd(PaintCmd::BeginMaskContent).unwrap();
    b.push_cmd(PaintCmd::Glass {
        spec: glass_spec(rect),
        opacity: 1.0,
    })
    .unwrap();
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();
    b.push_cmd(PaintCmd::PopClip).unwrap();
    let content3 = b.push_cmd(PaintCmd::BeginMaskContent).unwrap() as u32;
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();

    let list = b.finish();
    assert_eq!(list.clip_scopes().len(), 6);

    for (scope_idx, expected_content) in
        [(0, content0), (1, content1), (2, content2), (3, content3)]
    {
        let outcome = list
            .probe(
                Probe::Scope {
                    scope: ClipScopeId(scope_idx),
                    canvas: CANVAS,
                },
                &budget,
            )
            .unwrap();
        let ProbeOutcome::BackdropMask { prefix } = outcome else {
            panic!("scope {scope_idx} must return BackdropMask, got {outcome:?}");
        };
        assert_eq!(prefix, 0..(expected_content + 1));
        assert_eq!(
            list.commands[(prefix.end - 1) as usize],
            PaintCmd::BeginMaskContent
        );
    }

    // Scope 4 (clip) and Scope 5 (inner mask whose own source has no backdrop reader) stay standalone.
    for scope_idx in [4u32, 5] {
        assert!(matches!(
            list.probe(
                Probe::Scope {
                    scope: ClipScopeId(scope_idx),
                    canvas: CANVAS,
                },
                &budget,
            )
            .unwrap(),
            ProbeOutcome::List(_)
        ));
    }
}

#[test]
fn probe_rejects_invalid_command_box_and_scope_ids() {
    let budget = RequestMemoryBudget::new(MIB);
    let list = DisplayListBuilder::new(CANVAS, None, budget.clone())
        .unwrap()
        .finish();

    assert!(list.probe(Probe::Command(0), &budget).is_err());
    assert!(list.probe(Probe::Box(ProvenanceId(0)), &budget).is_err());
    assert!(
        list.probe(
            Probe::Scope {
                scope: ClipScopeId(0),
                canvas: CANVAS,
            },
            &budget,
        )
        .is_err()
    );
}

#[test]
fn probe_scope_remaps_side_tables_inside_mask_source() {
    let budget = RequestMemoryBudget::new(8 * MIB);
    let mut b = DisplayListBuilder::new(CANVAS, None, budget.clone()).unwrap();
    let p0 = b.push_path(PathData::rect([0.0, 0.0, 4.0, 4.0])).unwrap();
    for _ in 0..2 {
        b.push_cmd(solid_fill(p0, ColorRgba::new(0.1, 0.2, 0.3, 1.0)))
            .unwrap();
    }

    b.push_cmd(PaintCmd::PushMaskGroup {
        kind: MaskKind::Alpha,
        vector_mask: None,
    })
    .unwrap();
    let blur_idx = b
        .push_cmd(PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: Some(3.0),
            bg_blurs: Vec::new(),
            bounds_hint: None,
        })
        .unwrap();
    let (prog, tex) = (prog_spec(1.0, 3.0), tex_spec(9));
    b.mark_progressive_layer_blur(blur_idx, prog).unwrap();
    b.mark_texture_layer(blur_idx, tex).unwrap();
    let g_start = b.commands.len();
    let g = b.push_path(PathData::rect([5.0, 5.0, 25.0, 25.0])).unwrap();
    b.push_cmd(solid_fill(g, ColorRgba::new(1.0, 1.0, 1.0, 1.0)))
        .unwrap();
    b.mark_glyph(g_start).unwrap();
    b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
    b.push_cmd(PaintCmd::BeginMaskContent).unwrap();
    b.push_cmd(PaintCmd::PopMaskGroup).unwrap();
    let list = b.finish();

    let ProbeOutcome::List(probed) = list
        .probe(
            Probe::Scope {
                scope: ClipScopeId(0),
                canvas: CANVAS,
            },
            &budget,
        )
        .unwrap()
    else {
        panic!("expected standalone probe for backdrop-independent mask");
    };
    assert_eq!(probed.progressive_layer_blur(1), Some(prog));
    assert_eq!(probed.texture_layer(1), Some(tex));
    assert_eq!(probed.glyph_runs().len(), 1);
    assert_eq!(probed.glyph_runs()[0].commands(), 2..3);
    let img = render_cpu(*probed);
    assert_eq!(pixel(&img, 15, 15), [255, 255, 255, 255]);
}
