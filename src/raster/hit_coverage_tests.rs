use super::tests::{
    BLUE, GREEN, MIB, RED, WHITE, build_with_ctx, doc_with, frame_node, grid, hit_ids, hit_names,
    node, record_doc, record_named, rect_node, solid,
};
use super::{HitGrid, hits_at};
use crate::assets::WorkspaceAssetStore;
use crate::engine::resolve_document_view;
use crate::ir::{
    AkDesignDocument, BlendMode, ColorRgba, FigmaRounding, MaskKind, NodeId, NodeKind,
    RenderBackend, ResolvedView, RgbaImage, Stroke, StrokeAlign, Transform2D,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::RasterOptions;
use crate::raster::display_list::{NodeNotes, PaintCmd, PathData, PathFillRule, ResolvedPaint};
use crate::raster::exact::{SAMPLE_OFFSETS_SIXTEENTHS, luminance};
use crate::raster::frame::{FrameHead, render_frame};
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

#[test]
fn disjoint_pass_and_texel_coverage_is_no_hit() {
    assert_eq!(SAMPLE_OFFSETS_SIXTEENTHS[0][0], 6);
    assert_eq!(SAMPLE_OFFSETS_SIXTEENTHS[1][0], 14);
    assert_eq!(SAMPLE_OFFSETS_SIXTEENTHS[2][0], 2);
    assert_eq!(SAMPLE_OFFSETS_SIXTEENTHS[3][0], 10);

    let assets = WorkspaceAssetStore::new();
    let build_pair = |clip_rect: [f32; 4], fill_xywh: [f32; 4]| {
        build_with_ctx(
            vec![rect_node("box", fill_xywh, RED)],
            [0.0, 0.0, 16.0, 16.0],
            |ctx| {
                let cp = ctx.builder.push_path(PathData::rect(clip_rect)).unwrap();
                ctx.builder
                    .push_cmd(PaintCmd::PushClip {
                        path: cp,
                        fill_rule: PathFillRule::NonZero,
                        transform: Transform2D::identity(),
                        inverted: false,
                    })
                    .unwrap();
                record_named(ctx, "box");
                ctx.builder.push_cmd(PaintCmd::PopClip).unwrap();
            },
        )
    };

    // Disjoint passes inside texel (10, 10): clip takes passes 2 & 0; fill takes passes 3 & 1.
    let disjoint_pass = build_pair([5.0, 5.0, 5.25, 5.5], [5.25, 5.0, 0.25, 0.5]);
    assert!(hit_names(&disjoint_pass, grid([5, 5], [16, 16]), 4, &assets).is_empty());

    // Disjoint texels inside pixel (5, 5): clip takes top-left texel, fill takes bottom-right.
    let disjoint_texel = build_pair([5.0, 5.0, 5.5, 5.5], [5.5, 5.5, 0.5, 0.5]);
    assert!(hit_names(&disjoint_texel, grid([5, 5], [16, 16]), 4, &assets).is_empty());

    // Overlapping on pass 0 (x = 5.1875, y = 5.0625) hits.
    let single_pass_overlap = build_pair([5.0, 5.0, 5.22, 5.5], [5.15, 5.0, 0.35, 0.5]);
    assert_eq!(
        hit_names(&single_pass_overlap, grid([5, 5], [16, 16]), 4, &assets),
        ["box"]
    );
}

#[test]
fn luminance_mask_rounding_plugin_vs_export() {
    assert_eq!(luminance([11, 12, 0, 13], FigmaRounding::Plugin), 0);
    assert!(luminance([11, 12, 0, 13], FigmaRounding::Export) > 0);

    let assets = WorkspaceAssetStore::new();
    let list = build_with_ctx(
        vec![rect_node("masked", [0.0, 0.0, 20.0, 20.0], WHITE)],
        [0.0, 0.0, 20.0, 20.0],
        |ctx| {
            let rect = ctx
                .builder
                .push_path(PathData::rect([0.0, 0.0, 20.0, 20.0]))
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::PushMaskGroup {
                    kind: MaskKind::Luminance,
                    vector_mask: None,
                })
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::FillPath {
                    path: rect,
                    fill_rule: PathFillRule::NonZero,
                    transform: Transform2D::identity(),
                    node_size: [20.0, 20.0],
                    paint: ResolvedPaint::Constant([11.0 / 255.0, 12.0 / 255.0, 0.0, 13.0 / 255.0]),
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                })
                .unwrap();
            ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();
            record_named(ctx, "masked");
            ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
        },
    );

    let plugin_grid = HitGrid {
        rounding: FigmaRounding::Plugin,
        ..grid([10, 10], [20, 20])
    };
    let export_grid = HitGrid {
        rounding: FigmaRounding::Export,
        ..grid([10, 10], [20, 20])
    };
    assert!(hit_names(&list, plugin_grid, 4, &assets).is_empty());
    assert_eq!(hit_names(&list, export_grid, 4, &assets), ["masked"]);
}

#[test]
fn two_instances_of_one_component_have_distinct_hits() {
    let icons = LucideIconResolver::new();
    let shaper = CosmicTextShaper::new();
    let assets = WorkspaceAssetStore::new();
    let crop = [0.0, 0.0, 100.0, 40.0];

    let comp_rect = rect_node("comp_rect", [0.0, 0.0, 20.0, 20.0], RED);
    let comp = node(
        "comp",
        NodeKind::Component,
        [0.0, 0.0, 20.0, 20.0],
        &["comp_rect"],
    );
    let mut inst_a = node("inst_a", NodeKind::Instance, [5.0, 5.0, 20.0, 20.0], &[]);
    inst_a.component_id = Some(NodeId::new("comp"));
    let mut inst_b = node("inst_b", NodeKind::Instance, [55.0, 5.0, 20.0, 20.0], &[]);
    inst_b.component_id = Some(NodeId::new("comp"));

    let root = frame_node("root", crop, &["inst_a", "inst_b"]);
    let doc = doc_with(vec![root, comp, comp_rect, inst_a, inst_b], &["root"]);
    let resolved =
        resolve_document_view(&doc, None, None, &shaper, &DesignLimits::default()).unwrap();
    let list = record_doc(&doc, &resolved, crop, NodeNotes::Provenance, &icons);

    let hits_a = hit_ids(&list, grid([15, 15], [100, 40]), 4);
    let hits_b = hit_ids(&list, grid([65, 15], [100, 40]), 4);
    assert_eq!(hits_a.len(), 1);
    assert_eq!(hits_b.len(), 1);
    assert_ne!(hits_a[0], hits_b[0]);
    let row_a = &list.nodes()[hits_a[0].0 as usize];
    let row_b = &list.nodes()[hits_b[0].0 as usize];
    assert_eq!(row_a.node_id, NodeId::new("comp_rect"));
    assert_eq!(row_b.node_id, NodeId::new("comp_rect"));
    assert_ne!(row_a.occurrence_id, row_b.occurrence_id);
    assert!(hit_names(&list, grid([40, 15], [100, 40]), 4, &assets).is_empty());
}

#[test]
fn order_limit_dedup_and_removal_oracle() {
    let icons = LucideIconResolver::new();
    let assets = WorkspaceAssetStore::new();
    let crop = [0.0, 0.0, 60.0, 60.0];

    let back = rect_node("back", [5.0, 5.0, 50.0, 50.0], RED);
    let mid = rect_node("mid", [10.0, 10.0, 35.0, 35.0], GREEN);
    let mut front = rect_node("front", [15.0, 15.0, 20.0, 20.0], BLUE);
    front.fills.push(solid(ColorRgba::new(1.0, 1.0, 0.0, 0.5)));
    front.strokes = vec![Stroke {
        paint: solid(WHITE),
        weight: 2.0,
        align: StrokeAlign::Inside,
        ..Stroke::default()
    }];

    let root = frame_node("root", crop, &["back", "mid", "front"]);
    let doc = doc_with(vec![root, back, mid, front], &["root"]);
    let resolved = ResolvedView::default();
    let list = record_doc(&doc, &resolved, crop, NodeNotes::Provenance, &icons);
    let sz = [60, 60];

    assert!(hit_names(&list, grid([25, 25], sz), 0, &assets).is_empty());
    assert_eq!(hit_names(&list, grid([25, 25], sz), 1, &assets), ["front"]);
    assert_eq!(
        hit_names(&list, grid([25, 25], sz), 2, &assets),
        ["front", "mid"]
    );
    assert_eq!(
        hit_names(&list, grid([25, 25], sz), 10, &assets),
        ["front", "mid", "back"]
    );

    let render = |d: &AkDesignDocument| -> RgbaImage {
        let dl = record_doc(d, &resolved, crop, NodeNotes::Provenance, &icons);
        let head = FrameHead {
            size: [60.0, 60.0],
            background: None,
        };
        let opts = RasterOptions {
            backend: RenderBackend::Cpu,
            scale: 1.0,
            ..RasterOptions::default()
        };
        render_frame(head, &opts, &assets, || Ok(dl), &|| 0)
            .unwrap()
            .image
    };
    let px = |img: &RgbaImage, x: u32, y: u32| -> [u8; 4] {
        let i = ((y * img.width + x) * 4) as usize;
        img.pixels[i..i + 4].try_into().unwrap()
    };
    let full_img = render(&doc);
    for pt in [[7, 7], [12, 12], [25, 25], [2, 2]] {
        let full_hits = hit_names(&list, grid(pt, sz), usize::MAX, &assets);
        for candidate in ["back", "mid", "front"] {
            let mut without = doc.clone();
            without
                .nodes
                .get_mut(&NodeId::new(candidate))
                .unwrap()
                .visible = false;
            let changed = px(&render(&without), pt[0], pt[1]) != px(&full_img, pt[0], pt[1]);
            if changed {
                assert!(
                    full_hits.iter().any(|h| h == candidate),
                    "removing {candidate} changed pixel {pt:?} but it was missing from {full_hits:?}"
                );
            }
        }
    }
}

#[test]
fn nested_masks_count_both_in_mask_drawn_and_cache_per_scope() {
    let assets = WorkspaceAssetStore::new();
    let list = build_with_ctx(
        vec![
            rect_node("a", [0.0, 0.0, 40.0, 40.0], RED),
            rect_node("b", [0.0, 0.0, 40.0, 40.0], BLUE),
        ],
        [0.0, 0.0, 40.0, 40.0],
        |ctx| {
            let outer = ctx
                .builder
                .push_path(PathData::rect([0.0, 0.0, 30.0, 30.0]))
                .unwrap();
            let inner = ctx
                .builder
                .push_path(PathData::rect([10.0, 10.0, 30.0, 30.0]))
                .unwrap();
            let fill_white = |path| PaintCmd::FillPath {
                path,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [40.0, 40.0],
                paint: ResolvedPaint::Solid(WHITE),
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            };
            ctx.builder
                .push_cmd(PaintCmd::PushMaskGroup {
                    kind: MaskKind::Alpha,
                    vector_mask: None,
                })
                .unwrap();
            ctx.builder.push_cmd(fill_white(outer)).unwrap();
            ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();

            ctx.builder
                .push_cmd(PaintCmd::PushMaskGroup {
                    kind: MaskKind::Alpha,
                    vector_mask: None,
                })
                .unwrap();
            ctx.builder.push_cmd(fill_white(inner)).unwrap();
            ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();

            record_named(ctx, "a");
            record_named(ctx, "b");

            ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
            ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
        },
    );

    let budget = RequestMemoryBudget::new(8 * MIB);
    let result = hits_at(&list, grid([20, 20], [40, 40]), 10, &assets, &budget).unwrap();
    assert!(result.unresolved_masks.is_empty());
    assert_eq!(result.hits.len(), 2);
    // Both masks probed once each (5 cmds * 4 passes = 20 each), cached across "b" and "a".
    assert_eq!(result.work.mask_drawn, (5 + 5) * 4);
    assert_eq!(result.work.candidates, 2);
    assert_eq!(result.work.drawn, 2 * 4);
}
