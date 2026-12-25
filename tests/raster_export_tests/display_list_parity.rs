use std::mem::size_of;

#[cfg(not(feature = "gpu"))]
use akort_design::error::DesignError;
use akort_design::ir::{
    AkDesignDocument, BlendMode, BooleanOp, CapabilityDiagnostic, ColorRgba, LayoutBox, NodeId,
    NodeKind, OccurrenceId, PageMeta, ResolvedView, RgbaImage, Stroke, StrokeAlign, Transform2D,
    VectorData,
};
use akort_design::raster::display_list::{
    BgBlurSpec, BooleanExpr, DisplayList, DisplayListBuilder, PackedGradientStop, PaintCmd,
    PathData, PathFillRule, PathVerb, Placement,
};
use akort_design::raster::{
    RasterOptions, RasterOutput, Rasterizer, RenderBackend, RequestMemoryBudget,
    ResolvedRenderBackend, encode_rgba_png_deterministic_budgeted,
};

use crate::common::{
    MockAssets, MockIcons, MockTextShaper, make_node, memory_ceiling_budget, pixel_at, solid_paint,
};

const PAGE: &str = "page";
pub(crate) const BOARD: &str = "board";
pub(crate) const BUDGET_FALLBACK: &str = "SupersampleBudgetFallback";
const GPU_FALLBACK: &str = "GpuFallbackToCpu";
pub(crate) const RED: [u8; 4] = [255, 0, 0, 255];
pub(crate) const BLUE: [u8; 4] = [0, 0, 255, 255];
pub(crate) const CLEAR: [u8; 4] = [0; 4];

pub(crate) fn diag_count(out: &RasterOutput, code: &str) -> usize {
    out.diagnostics.iter().filter(|d| d.code == code).count()
}

fn png_peak_bytes(image: &RgbaImage) -> usize {
    let budget = memory_ceiling_budget();
    encode_rgba_png_deterministic_budgeted(image, &budget).expect("encode reference png");
    budget.peak_bytes()
}

fn page_of(root_children: Vec<NodeId>) -> PageMeta {
    PageMeta {
        id: NodeId::new(PAGE),
        name: "Page".to_owned(),
        background: None,
        root_children,
    }
}

#[test]
fn display_list_budget_is_released_before_png_encoding() {
    const NODES: usize = 2_000;
    const CMDS_PER_NODE: usize = 3; // BeginSubtree, FillPath, EndSubtree
    const EDGE: usize = 64;

    let mut doc = AkDesignDocument::default();
    let mut roots = Vec::with_capacity(NODES);
    for i in 0..NODES {
        let (x, y) = ((i % 8 * 8) as f32, (i / 8 % 8 * 8) as f32);
        let mut rect = make_node(&format!("r{i}"), NodeKind::Rectangle, x, y, 8.0, 8.0);
        rect.fills
            .push(solid_paint((i % 7) as f32 / 6.0, 0.5, 0.25, 1.0));
        roots.push(rect.id.clone());
        doc.nodes.insert(rect.id.clone(), rect);
    }
    doc.pages.push(page_of(roots));

    let (shaper, assets) = (MockTextShaper::new(), MockAssets::new());
    let resolved = ResolvedView::default();
    let budget = memory_ceiling_budget();
    let opts = RasterOptions {
        budget: budget.clone(),
        ..RasterOptions::default()
    };
    let out = Rasterizer::new(&doc, &resolved, &assets, &shaper, &MockIcons)
        .render_page(&NodeId::new(PAGE), &opts)
        .expect("render page with many nodes");
    assert_eq!((out.image.width, out.image.height), (64, 64));
    assert_eq!(diag_count(&out, BUDGET_FALLBACK), 0);

    let canvas = EDGE * EDGE * 4;
    let ir_min = NODES * CMDS_PER_NODE * size_of::<PaintCmd>();
    let png_peak = png_peak_bytes(&out.image);
    // Rect paths own 5 verbs + 4 points, arenas over-allocate by up to 1/8 + 16 slots, and the 2x band is 4x the canvas.
    let spare_slots = |len: usize| len / 8 + 16;
    let rect_path = size_of::<PathData>() + 5 * size_of::<PathVerb>() + 4 * size_of::<[f32; 2]>();
    let growth = spare_slots(NODES * CMDS_PER_NODE) * size_of::<PaintCmd>()
        + spare_slots(NODES) * size_of::<PathData>();
    let slack = NODES * rect_path + growth + 4 * canvas;
    assert!(ir_min > 8 * canvas, "IR must dwarf the canvas: {ir_min}");
    assert!(slack < png_peak, "no margin: slack {slack}, png {png_peak}");

    let peak = budget.peak_bytes();
    assert!(
        peak >= canvas + ir_min,
        "IR was never charged: peak {peak}, ir_min {ir_min}"
    );
    assert!(
        peak < canvas + ir_min + png_peak,
        "IR still reserved during PNG encoding: peak {peak}, ir_min {ir_min}, png {png_peak}"
    );

    let retained = out.image.budget_guard.reserved_bytes() + out.budget_guard.reserved_bytes();
    assert!(retained >= canvas + out.png_bytes.len());
    assert_eq!(budget.current_bytes(), retained);
    drop(out);
    assert_eq!(budget.current_bytes(), 0);
}

pub(crate) const STROKE_W: usize = 2048;
pub(crate) const STROKE_H: usize = 64;

fn stroke_doc() -> (AkDesignDocument, ResolvedView) {
    let (w, h) = (STROKE_W as f32, STROKE_H as f32);
    let mut board = make_node(BOARD, NodeKind::Frame, 0.0, 0.0, w, h);
    board.is_artboard = true;
    board.clips_content = true;

    let mut dashed = make_node("dashed", NodeKind::Rectangle, 8.0, 8.0, 40.0, 40.0);
    dashed.strokes.push(Stroke {
        paint: solid_paint(1.0, 0.0, 0.0, 1.0),
        weight: 4.0,
        align: StrokeAlign::Inside,
        dash_pattern: vec![8.0, 8.0],
        ..Stroke::default()
    });

    let mut miter = make_node("miter", NodeKind::Vector, 80.0, 8.0, 48.0, 48.0);
    miter.vector = Some(VectorData {
        path_commands: vec!["M 8 40 L 24 8 L 40 40".to_owned()],
        ..VectorData::default()
    });
    miter.strokes.push(Stroke {
        paint: solid_paint(0.0, 1.0, 0.0, 1.0),
        weight: 8.0,
        align: StrokeAlign::Center,
        miter_limit: 10.0,
        ..Stroke::default()
    });

    // Authored at 16x16 and laid out at 48x32, so geometry scales by (3, 2) but the weight must not.
    let mut resized = make_node("resized", NodeKind::Vector, 160.0, 8.0, 16.0, 16.0);
    let line = vec!["M 2 8 L 14 8".to_owned()];
    resized.vector = Some(VectorData {
        path_commands: line.clone(),
        stroke_path_commands: line,
        ..VectorData::default()
    });
    resized.strokes.push(Stroke {
        paint: solid_paint(0.0, 0.0, 1.0, 1.0),
        weight: 4.0,
        align: StrokeAlign::Center,
        ..Stroke::default()
    });
    let mut resolved = ResolvedView::default();
    resolved.layout.insert(
        OccurrenceId::new("resized"),
        LayoutBox {
            x: 160.0,
            y: 8.0,
            width: 48.0,
            height: 32.0,
            render_x: 160.0,
            render_y: 8.0,
            render_width: 48.0,
            render_height: 32.0,
        },
    );

    board.children = vec![dashed.id.clone(), miter.id.clone(), resized.id.clone()];
    let mut doc = AkDesignDocument::default();
    doc.pages.push(page_of(vec![board.id.clone()]));
    for node in [board, dashed, miter, resized] {
        doc.nodes.insert(node.id.clone(), node);
    }
    (doc, resolved)
}

fn render_strokes(backend: RenderBackend, budget: RequestMemoryBudget) -> RasterOutput {
    let (doc, resolved) = stroke_doc();
    let (shaper, assets) = (MockTextShaper::new(), MockAssets::new());
    let opts = RasterOptions {
        budget,
        backend,
        ..RasterOptions::default()
    };
    Rasterizer::new(&doc, &resolved, &assets, &shaper, &MockIcons)
        .render_node(&NodeId::new(BOARD), &opts)
        .expect("render stroke board")
}

pub(crate) fn forced_1x_budget(ample: &RgbaImage) -> RequestMemoryBudget {
    let spare = png_peak_bytes(ample) + 64 * 1024;
    // The planner offers half the spare budget and needs at least 32 rows of the 2x-wide band.
    let min_band = STROKE_W * 2 * 4 * 32;
    assert!(spare / 2 < min_band, "budget {spare} would allow 2x");
    RequestMemoryBudget::new(STROKE_W * STROKE_H * 4 + spare)
}

#[test]
fn stroke_paths_agree_between_2x_and_forced_1x() {
    const GREEN: [u8; 4] = [0, 255, 0, 255];

    let at_2x = render_strokes(RenderBackend::Cpu, memory_ceiling_budget());
    assert_eq!((at_2x.image.width, at_2x.image.height), (2048, 64));
    assert_eq!(diag_count(&at_2x, BUDGET_FALLBACK), 0);
    let at_1x = render_strokes(RenderBackend::Cpu, forced_1x_budget(&at_2x.image));
    assert_eq!(diag_count(&at_1x, BUDGET_FALLBACK), 1);

    for (label, x, y, want) in [
        ("corner half dash", 9, 9, RED),
        ("dash after the corner", 20, 9, RED),
        ("inner half of an inside dash", 20, 11, RED),
        ("dash gap", 14, 9, CLEAR),
        ("second whole dash", 34, 9, RED),
        ("outside the inside-aligned dash", 20, 6, CLEAR),
        ("unfilled rect interior", 28, 28, CLEAR),
        ("miter tip beyond any round join", 103, 10, GREEN),
        ("above the miter tip", 103, 5, CLEAR),
        ("miter leg", 96, 32, GREEN),
        ("between the miter legs", 104, 38, CLEAR),
        ("resized stroke", 184, 23, BLUE),
        ("resized stroke far end", 200, 23, BLUE),
        ("past the resized stroke end", 204, 23, CLEAR),
        ("resized stroke keeps its weight", 184, 20, CLEAR),
        ("authored position before resize", 170, 15, CLEAR),
    ] {
        let (hi, lo) = (pixel_at(&at_2x.image, x, y), pixel_at(&at_1x.image, x, y));
        for (scale, got) in [("2x", hi), ("1x", lo)] {
            let near = got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 3);
            assert!(near, "{label} at {scale} ({x},{y}): {got:?} != {want:?}");
        }
        let agree = hi.iter().zip(lo).all(|(a, b)| a.abs_diff(b) <= 3);
        assert!(agree, "{label} ({x},{y}): 2x {hi:?} vs 1x {lo:?}");
    }
}

#[test]
fn auto_backend_matches_cpu_and_reports_the_fallback_once() {
    let check_auto = |make_budget: &dyn Fn() -> RequestMemoryBudget, want_budget_fb: usize| {
        let cpu = render_strokes(RenderBackend::Cpu, make_budget());
        assert_eq!(cpu.backend_used, ResolvedRenderBackend::Cpu);
        assert_eq!(diag_count(&cpu, GPU_FALLBACK), 0);
        let auto = render_strokes(RenderBackend::Auto, make_budget());
        if auto.backend_used == ResolvedRenderBackend::Gpu {
            #[cfg(not(feature = "gpu"))]
            panic!("gpu backend resolved without gpu feature");
            assert_eq!(diag_count(&auto, GPU_FALLBACK), 0);
            assert_eq!(auto.image.width, cpu.image.width);
            assert_eq!(auto.image.height, cpu.image.height);
        } else {
            assert_eq!(diag_count(&auto, GPU_FALLBACK), 1);
            assert_eq!(diag_count(&auto, BUDGET_FALLBACK), want_budget_fb);
            assert!(auto.image.pixels == cpu.image.pixels);
        }
        cpu
    };
    let cpu = check_auto(&memory_ceiling_budget, 0);
    let _ = check_auto(&|| forced_1x_budget(&cpu.image), 1);
}

#[test]
fn gpu_backend_is_rejected_by_every_entry_point() {
    let (doc, resolved) = stroke_doc();
    let (shaper, assets) = (MockTextShaper::new(), MockAssets::new());
    let r = Rasterizer::new(&doc, &resolved, &assets, &shaper, &MockIcons);
    let opts = RasterOptions {
        backend: RenderBackend::Gpu,
        ..RasterOptions::default()
    };
    let (board, page, mut streamed) = (NodeId::new(BOARD), NodeId::new(PAGE), 0_usize);
    let n = r.render_node(&board, &opts);
    let p = r.render_page(&page, &opts);
    let s = r.render_artboards_streaming(&page, &opts, |_| {
        streamed += 1;
        Ok(())
    });
    #[cfg(not(feature = "gpu"))]
    {
        assert!(matches!(n, Err(DesignError::UnsupportedFeature(_))));
        assert!(matches!(p, Err(DesignError::UnsupportedFeature(_))));
        assert!(matches!(s, Err(DesignError::UnsupportedFeature(_))));
        assert_eq!((streamed, opts.budget.peak_bytes()), (0, 0));
    }
    #[cfg(feature = "gpu")]
    {
        assert_eq!(
            n.expect("gpu node").backend_used,
            ResolvedRenderBackend::Gpu
        );
        assert_eq!(
            p.expect("gpu page").backend_used,
            ResolvedRenderBackend::Gpu
        );
        s.expect("gpu stream");
        assert_eq!(streamed, 1);
    }
}

fn with_slack<T>(items: impl IntoIterator<Item = T>) -> Vec<T> {
    let mut out = Vec::with_capacity(50);
    out.extend(items);
    out
}

fn slack_string(text: &str) -> String {
    let mut out = String::with_capacity(200);
    out.push_str(text);
    out
}

fn vec_bytes<T>(items: &Vec<T>) -> usize {
    items.capacity() * size_of::<T>()
}

fn expr_heap_bytes(expr: &BooleanExpr) -> usize {
    match expr {
        BooleanExpr::Leaf { .. } => 0,
        BooleanExpr::Combine { children, .. } => {
            vec_bytes(children) + children.iter().map(expr_heap_bytes).sum::<usize>()
        }
    }
}

fn cmd_heap_bytes(cmd: &PaintCmd) -> usize {
    match cmd {
        PaintCmd::PushIsolatedLayer { bg_blurs, .. } => vec_bytes(bg_blurs),
        PaintCmd::DrawSvgIcon { tinted_svg, .. } => tinted_svg.capacity(),
        _ => 0,
    }
}

fn allocated_bytes(dl: &DisplayList) -> usize {
    let mut total = vec_bytes(&dl.paths)
        + vec_bytes(&dl.gradient_stops)
        + vec_bytes(&dl.booleans)
        + vec_bytes(&dl.commands)
        + vec_bytes(&dl.diagnostics);
    for path in &dl.paths {
        total += vec_bytes(&path.verbs) + vec_bytes(&path.points);
    }
    for diag in &dl.diagnostics {
        total += diag.code.capacity() + diag.message.capacity();
        total += diag.node_id.as_ref().map_or(0, String::capacity);
    }
    total += dl.booleans.iter().map(expr_heap_bytes).sum::<usize>();
    total + dl.commands.iter().map(cmd_heap_bytes).sum::<usize>()
}

#[test]
fn display_list_reservation_covers_allocated_capacity() {
    const SUBTREES: usize = 1_364;
    let identity = Transform2D::identity();
    let color = ColorRgba::new(1.0, 0.0, 0.0, 1.0);

    let budget = memory_ceiling_budget();
    let mut builder =
        DisplayListBuilder::new([0.0, 0.0, 8.0, 8.0], None, budget.clone()).expect("builder");
    let line = PathData {
        verbs: with_slack([PathVerb::MoveTo, PathVerb::LineTo]),
        points: with_slack([[0.0, 0.0], [8.0, 8.0]]),
        bounds: [0.0, 0.0, 8.0, 8.0],
        placement: Placement::Grid,
    };
    let path = builder.push_path(line).expect("path");
    let stops = [0.0, 1.0].map(|position| PackedGradientStop { position, color });
    builder.push_stops(with_slack(stops)).expect("stops");
    let leaf = || BooleanExpr::Leaf {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: identity,
    };
    let union = BooleanExpr::Combine {
        op: BooleanOp::Union,
        children: with_slack([leaf(), leaf()]),
    };
    builder.push_boolean(union).expect("boolean");
    let diag = CapabilityDiagnostic {
        code: slack_string("code"),
        node_id: Some(slack_string("node")),
        message: slack_string("message"),
    };
    builder.push_diagnostic_dedup(diag).expect("diagnostic");

    for _ in 0..SUBTREES {
        let begin = builder.begin_subtree(None).expect("begin subtree");
        let content = PaintCmd::DrawSvgIcon {
            tinted_svg: slack_string("<svg/>"),
            transform: identity,
            svg_size: [8.0, 8.0],
            node_size: [8.0, 8.0],
        };
        builder.push_cmd(content).expect("subtree content");
        builder.end_subtree(begin).expect("end subtree");
    }
    let blur = BgBlurSpec {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: identity,
        radius: 2.0,
        is_rect: true,
        is_in_round_clip: false,
        cut: None,
        ink: None,
    };
    for _ in 0..3 {
        let layer = PaintCmd::PushIsolatedLayer {
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            layer_blur_radius: None,
            bg_blurs: with_slack([blur]),
            bounds_hint: None,
        };
        for cmd in [layer, PaintCmd::PopIsolatedLayer] {
            builder.push_cmd(cmd).expect("layer command");
        }
    }

    let dl = builder.finish();
    assert_eq!(dl.commands.len(), 4_098);
    let (reserved, allocated) = (dl.reserved_bytes(), allocated_bytes(&dl));
    assert!(
        reserved >= allocated,
        "display list allocates {allocated} bytes but reserves only {reserved}"
    );
    assert_eq!(budget.current_bytes(), reserved);
    drop(dl);
    assert_eq!(budget.current_bytes(), 0);
}
