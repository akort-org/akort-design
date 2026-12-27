use super::*;
use crate::ir::{ColorRgba, CornerRadii, DynamicStroke, Effect, EffectKind, StrokeLook};
use crate::layout::bounds::stroked_box;
use crate::raster::display_list::PaintCmd;
use crate::raster::paint::with_test_wavering_sequence;
use crate::raster::svg_export::export_svg_with_budget;
use crate::traits::AssetLookup;

struct NoAssets;
impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

const SAMPLE_SEQ: [f64; 16] = [
    -0.405, 0.625, -0.325, -0.72, 0.04, 0.075, -0.63, -0.355, 0.805, -0.8, -0.285, -0.925, 0.27,
    -0.05, -0.385, -0.98,
];

fn solid_black() -> Paint {
    Paint {
        visible: true,
        opacity: 1.0,
        blend_mode: crate::ir::BlendMode::Normal,
        kind: PaintKind::Solid {
            color: ColorRgba {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            },
            token_ref: None,
        },
    }
}

fn wv_vector(
    path_cmd: &str,
    weight: f32,
    frequency: f32,
    wiggle: f32,
    smoothen: f32,
) -> (AkDesignDocument, NodeRecord) {
    let mut node = NodeRecord {
        id: NodeId::new("wv-node"),
        name: "wv-node".to_owned(),
        kind: NodeKind::Vector,
        width: 96.0,
        height: 48.0,
        strokes: vec![Stroke {
            paint: solid_black(),
            weight,
            align: StrokeAlign::Center,
            cap: StrokeCap::None,
            join: StrokeJoin::Miter,
            miter_limit: 4.0,
            dash_pattern: Vec::new(),
        }],
        vector: Some(VectorData {
            path_commands: vec![path_cmd.to_owned()],
            ..VectorData::default()
        }),
        stroke_look: Some(Box::new(StrokeLook {
            width_points: Vec::new(),
            dynamic: Some(DynamicStroke {
                frequency,
                wiggle,
                smoothen,
            }),
            stroke_seed: None,
        })),
        ..NodeRecord::default()
    };
    node.normalize();
    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(node.id.clone(), node.clone());
    (doc, node)
}

#[test]
fn wv_base_records_wiggled_outline_when_sequence_is_present() {
    let (doc, node) = wv_vector("M 0 24 L 4.8 24", 2.0, 0.3, 0.8, 0.5);
    with_test_wavering_sequence(&SAMPLE_SEQ, || {
        let (dl, _) = record(&doc, &node);
        assert!(
            dl.diagnostics.is_empty(),
            "straight wavering stroke within sequence should emit no diagnostics, got {:?}",
            dl.diagnostics
        );
        let outline = match dl.commands.as_slice() {
            [PaintCmd::FillPath { path, .. }] => dl.path(*path).expect("outline path"),
            other => panic!("expected FillPath for wavering stroke, got {other:?}"),
        };
        let [x0, y0, x1, y1] = outline.bounds;
        assert!(x0 > -1.0 && x0 < 0.0, "x0={x0}");
        assert!((4.78..=5.8).contains(&x1), "x1={x1}");
        assert!(y0 < 22.5, "expected wave to reach above 22.5, got y0={y0}");
        assert!(y1 > 25.5, "expected wave to reach below 25.5, got y1={y1}");
    });
}

#[test]
fn without_sequence_keeps_even_stroke_and_existing_message() {
    let (mut doc, node) = wv_vector("M 0 24 L 96 24", 2.0, 0.3, 0.8, 0.5);
    let (dl, _) = record(&doc, &node);
    assert!(
        matches!(dl.commands.as_slice(), [PaintCmd::StrokePath { .. }]),
        "without sequence should emit even StrokePath, got {:?}",
        dl.commands
    );
    let page_id = NodeId::new("page");
    doc.pages.push(crate::ir::PageMeta {
        id: page_id.clone(),
        name: "page".to_owned(),
        background: None,
        root_children: vec![node.id.clone()],
    });
    let svg = export_svg_with_budget(
        &doc,
        &page_id,
        &ResolvedView::default(),
        &NoAssets,
        &Noop,
        &Noop,
        &RequestMemoryBudget::new(4 * 1024 * 1024),
    )
    .unwrap();
    assert!(
        svg.diagnostics
            .iter()
            .any(|d| d.code == "StrokeLookNotDrawn"
                && d.message == "the wavering of this stroke is not drawn yet; it is an even line"),
        "expected existing undrawn message without sequence, got {:?}",
        svg.diagnostics
    );
}

#[test]
fn layout_bounds_and_svg_export_hold_wavering_strokes() {
    let (mut doc, node) = wv_vector("M 0 24 L 9.6 24", 2.0, 0.3, 4.0, 0.5);
    let mut line = node.clone();
    line.kind = NodeKind::Line;
    line.height = 0.0;

    // Without sequence, bounds match the even stroke (no change to production layout bounds).
    let even_line = stroked_box(&line, [0.0, 0.0, 9.6, 0.0], false);
    assert!(
        (even_line[1] - (-2.0)).abs() < 1e-3,
        "even_line={even_line:?}"
    );

    with_test_wavering_sequence(&SAMPLE_SEQ, || {
        // Active wavering expands bounds by wave amplitude + miter reach on all sides.
        let wv_vec = stroked_box(&node, [0.0, 24.0, 9.6, 24.0], false);
        assert!(wv_vec[1] <= 24.0 - 12.0 + 1e-3, "top={}", wv_vec[1]);
        assert!(wv_vec[3] >= 24.0 + 12.0 - 1e-3, "bottom={}", wv_vec[3]);

        let wv_line = stroked_box(&line, [0.0, 0.0, 9.6, 0.0], false);
        assert!(wv_line[1] <= -12.0 + 1e-3, "line top={}", wv_line[1]);
        assert!(wv_line[3] >= 12.0 - 1e-3, "line bottom={}", wv_line[3]);

        // SVG export writes the filled wavering outline with zero diagnostics.
        let page_id = NodeId::new("page");
        doc.pages.push(crate::ir::PageMeta {
            id: page_id.clone(),
            name: "page".to_owned(),
            background: None,
            root_children: vec![node.id.clone()],
        });
        let svg = export_svg_with_budget(
            &doc,
            &page_id,
            &ResolvedView::default(),
            &NoAssets,
            &Noop,
            &Noop,
            &RequestMemoryBudget::new(4 * 1024 * 1024),
        )
        .unwrap();
        assert!(
            svg.diagnostics.is_empty(),
            "svg diags={:?}",
            svg.diagnostics
        );
        assert!(svg.svg.contains("fill=\"#000000\""), "svg={}", svg.svg);
        assert!(!svg.svg.contains("stroke-width="), "svg={}", svg.svg);
    });
}

#[test]
fn clip_reach_detects_wave_crossing_round_clip_frame() {
    let (_, mut wave) = wv_vector("M 4 2 L 13.6 2", 2.0, 0.3, 3.0, 0.5);
    wave.id = NodeId::new("wave");
    wave.width = 20.0;
    wave.height = 4.0;
    let frame = NodeRecord {
        id: NodeId::new("clip-frame"),
        name: "clip-frame".to_owned(),
        kind: NodeKind::Frame,
        width: 24.0,
        height: 20.0,
        clips_content: true,
        corner_radii: CornerRadii::uniform(6.0),
        children: vec![wave.id.clone()],
        ..NodeRecord::default()
    };
    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(frame.id.clone(), frame.clone());
    doc.nodes.insert(wave.id.clone(), wave);

    with_test_wavering_sequence(&SAMPLE_SEQ, || {
        let resolved = ResolvedView::default();
        let noop = Noop;
        let mut ctx = make_ctx(&doc, &resolved, &noop);
        let roots = [(OccurrenceId::new("clip-frame"), NodeId::new("clip-frame"))];
        record_children_with_masks(&mut ctx, &roots, Transform2D::identity(), None).unwrap();
        let dl = ctx.finish();
        // Wave reaches above y = 0 (out of clip-frame's [0..20]), so PushClip is retained and recorded.
        assert!(
            dl.commands
                .iter()
                .any(|c| matches!(c, PaintCmd::PushClip { .. })),
            "expected PushClip when wave crosses rounded clip edge: {:?}",
            dl.commands
        );
        assert!(
            dl.commands
                .iter()
                .any(|c| matches!(c, PaintCmd::FillPath { .. })),
            "expected FillPath for wavering stroke inside clip frame"
        );
    });
}

#[cfg(feature = "gpu")]
#[test]
fn wavering_strokes_with_shadow_match_between_whole_frame_and_slices() {
    use crate::ir::{BlurLook, FigmaRounding};
    use crate::raster::display_list::record_node_display_list;
    use crate::raster::gpu::ForcedSlices;
    use crate::raster::gpu::device::{GpuContext, TexturePool};
    use crate::raster::gpu::images::GpuImageCache;
    use crate::raster::gpu::pipelines::GpuPipelines;
    use crate::raster::gpu::readback::readback_texture_rgba_blocking;
    use crate::raster::gpu::replay::{
        GpuReplayResources, GpuReplayTarget, render_display_list_to_texture,
    };
    use crate::raster::transforms::resolve_standalone_target;

    let Ok(mut ctx) = GpuContext::new_headless_blocking() else {
        return;
    };
    if ctx.is_software_adapter() {
        return;
    }

    let (_, mut straight) = wv_vector("M 0 24 L 220 24", 4.0, 0.5, 1.8, 0.5);
    straight.id = NodeId::new("straight");
    straight.width = 220.0;
    (straight.transform.m02, straight.transform.m12) = (20.0, 96.0);
    straight.effects.push(Effect {
        visible: true,
        blend_mode: crate::ir::BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 0.0, 0.45),
            offset_x: 3.0,
            offset_y: 5.0,
            radius: 6.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        },
    });
    let (_, mut curve) = wv_vector(
        "M 0 80 C 20 -20 50 -20 50 40 C 50 100 80 100 96 10",
        3.0,
        0.3,
        0.8,
        0.5,
    );
    curve.id = NodeId::new("curve");
    curve.height = 80.0;
    (curve.transform.m02, curve.transform.m12) = (180.0, 60.0);

    let board = NodeRecord {
        id: NodeId::new("board"),
        name: "board".to_owned(),
        kind: NodeKind::Frame,
        is_artboard: true,
        width: 320.0,
        height: 220.0,
        children: vec![straight.id.clone(), curve.id.clone()],
        ..NodeRecord::default()
    };
    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(board.id.clone(), board.clone());
    doc.nodes.insert(straight.id.clone(), straight);
    doc.nodes.insert(curve.id.clone(), curve);

    let dl = with_test_wavering_sequence(&SAMPLE_SEQ, || {
        let resolved = ResolvedView::default();
        let noop = Noop;
        let budget = RequestMemoryBudget::new(64 * 1024 * 1024);
        let target_spec = resolve_standalone_target(&doc, &resolved, &board.id).unwrap();
        let inputs = RecordInputs {
            doc: &doc,
            resolved: &resolved,
            shaper: &noop,
            icons: &noop,
            prepared: None,
            cosmic_shaper: None,
            limits: DesignLimits::default(),
            budget,
        };
        record_node_display_list(
            inputs,
            &target_spec,
            Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
            Some(1.0),
        )
        .unwrap()
        .0
    });

    let budget = RequestMemoryBudget::new(64 * 1024 * 1024);
    let pipes = GpuPipelines::new(&ctx.device);
    let mut pool = TexturePool::new(&ctx);
    let mut images = GpuImageCache::new(&ctx);
    let assets = NoAssets;
    let size = [320_u32, 220];
    let target = GpuReplayTarget {
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size: size,
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        rounding: FigmaRounding::DEFAULT,
        look: BlurLook::DEFAULT,
    };

    let render = |ctx: &mut GpuContext,
                  pool: &mut _,
                  images: &mut GpuImageCache,
                  forced: Option<ForcedSlices>| {
        ctx.forced_slices = forced;
        let mut diags = Vec::new();
        let res = GpuReplayResources {
            ctx,
            pipes: &pipes,
            pool,
            images,
            assets: &assets,
            budget: &budget,
        };
        let out = render_display_list_to_texture(res, &dl, target, &mut diags).unwrap();
        let (bytes, _guard) = readback_texture_rgba_blocking(
            ctx,
            ctx.vram_budget(),
            &budget,
            out.texture(),
            size[0],
            size[1],
            None,
        )
        .unwrap();
        bytes
    };

    let whole = render(&mut ctx, &mut pool, &mut images, None);
    for grid in [[2, 2], [3, 2]] {
        let sliced = render(
            &mut ctx,
            &mut pool,
            &mut images,
            Some(ForcedSlices::Grid(grid)),
        );
        assert_eq!(
            whole, sliced,
            "slice grid {grid:?} differed from whole frame"
        );
    }
}
