use super::*;
use crate::ir::{ColorRgba, Effect, EffectKind, StrokeLook, WidthPoint};
use crate::layout::bounds::stroked_box;
use crate::raster::display_list::PaintCmd;
use crate::raster::svg_export::export_svg_with_budget;
use crate::traits::AssetLookup;

struct NoAssets;
impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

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

fn wp(position: f32, ascent: f32, descent: f32, segment: i32) -> WidthPoint {
    WidthPoint {
        position,
        ascent,
        descent,
        segment,
    }
}

fn wp_vector(
    path_cmd: &str,
    weight: f32,
    points: Vec<WidthPoint>,
) -> (AkDesignDocument, NodeRecord) {
    let mut node = NodeRecord {
        id: NodeId::new("wp-node"),
        name: "wp-node".to_owned(),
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
            width_points: points,
            dynamic: None,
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
fn wp_base_records_tapered_outline_reaching_full_weight_without_diagnostics() {
    let points = vec![wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 1.0, 0)];
    let (doc, node) = wp_vector("M 0 24 L 96 24", 16.0, points);
    let (dl, _) = record(&doc, &node);
    assert!(
        dl.diagnostics.is_empty(),
        "straight variable-width stroke should emit no diagnostics, got {:?}",
        dl.diagnostics
    );
    let outline = match dl.commands.as_slice() {
        [PaintCmd::FillPath { path, .. }] => dl.path(*path).expect("outline path"),
        other => panic!("expected FillPath for variable-width stroke, got {other:?}"),
    };
    let [x0, y0, x1, y1] = outline.bounds;
    assert!((x0 - 0.0).abs() < 1e-3, "x0={x0}");
    assert!((x1 - 96.0).abs() < 1e-3, "x1={x1}");
    assert!((y0 - 8.0).abs() < 1e-3, "y0={y0}");
    assert!((y1 - 40.0).abs() < 1e-3, "y1={y1}");
}

#[test]
fn layout_bounds_and_svg_export_hold_double_width_variable_strokes() {
    let points = vec![
        wp(0.0, 0.0, 0.0, 0),
        wp(0.5, 1.0, 1.0, 0),
        wp(1.0, 0.0, 0.0, 0),
    ];
    let (mut doc, node) = wp_vector("M 0 24 L 96 24", 16.0, points.clone());
    // Vector bounds: ascent=1 expands by full weight (16) on each side, not half (8).
    let box_bounds = stroked_box(&node, [0.0, 24.0, 96.0, 24.0], false);
    assert!((box_bounds[1] - 8.0).abs() < 1e-3, "top={}", box_bounds[1]);
    assert!(
        (box_bounds[3] - 40.0).abs() < 1e-3,
        "bottom={}",
        box_bounds[3]
    );

    // Line bounds: horizontal line at y=-8 with ascent=1 expands 24 above and 8 below.
    let mut line = node.clone();
    line.kind = NodeKind::Line;
    line.height = 0.0;
    let line_bounds = stroked_box(&line, [0.0, 0.0, 96.0, 0.0], false);
    assert!(
        line_bounds[1] <= -24.0 + 1e-3,
        "line top={}",
        line_bounds[1]
    );
    assert!(
        line_bounds[3] >= 8.0 - 1e-3,
        "line bottom={}",
        line_bounds[3]
    );

    // SVG export writes the filled variable-width outline without stroke diagnostics.
    let mut page = crate::ir::PageMeta {
        id: NodeId::new("page"),
        name: "page".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![node.id.clone()],
    };
    page.root_children = vec![node.id.clone()];
    doc.pages.push(page);
    let noop = Noop;
    let assets = NoAssets;
    let budget = RequestMemoryBudget::new(4 * 1024 * 1024);
    let page_id = NodeId::new("page");
    let svg = export_svg_with_budget(
        &doc,
        &page_id,
        &ResolvedView::default(),
        &assets,
        &noop,
        &noop,
        &budget,
    )
    .unwrap();
    assert!(
        svg.diagnostics.is_empty(),
        "svg diags={:?}",
        svg.diagnostics
    );
    assert!(svg.svg.contains("<path"), "svg missing path: {}", svg.svg);
    assert!(
        svg.svg.contains("fill=\"#000000\""),
        "svg missing filled variable-width stroke: {}",
        svg.svg
    );
    assert!(
        !svg.svg.contains("stroke-width="),
        "svg fell back to even stroke: {}",
        svg.svg
    );

    // Curved variable-width stroke exports without approximation diagnostics now that curves are proven.
    let (mut cdoc, mut cnode) = wp_vector(
        "M 0 80 C 20 -20 50 -20 50 40 C 50 100 80 100 96 10",
        12.0,
        vec![wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 1.0, 0)],
    );
    cnode.height = 80.0;
    cnode.effects.push(Effect {
        visible: true,
        blend_mode: crate::ir::BlendMode::Normal,
        kind: EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 0.0, 0.5),
            offset_x: 0.0,
            offset_y: 4.0,
            radius: 4.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        },
        color_token: None,
    });
    cdoc.nodes.insert(cnode.id.clone(), cnode.clone());
    cdoc.pages.push(crate::ir::PageMeta {
        id: page_id.clone(),
        name: "page".to_owned(),
        background: None,
        background_token: None,
        root_children: vec![cnode.id.clone()],
    });
    let csvg = export_svg_with_budget(
        &cdoc,
        &page_id,
        &ResolvedView::default(),
        &assets,
        &noop,
        &noop,
        &budget,
    )
    .unwrap();
    assert!(
        csvg.diagnostics.is_empty(),
        "expected no diagnostics for proven curved variable-width stroke in SVG export, got {:?}",
        csvg.diagnostics
    );
}

#[test]
fn standalone_vertical_line_export_holds_widened_round_caps_matching_padded_board() {
    use crate::raster::transforms::resolve_standalone_target;
    use crate::raster::{RasterOptions, Rasterizer, RenderBackend};

    let mut line = NodeRecord {
        id: NodeId::new("vline"),
        name: "vline".to_owned(),
        kind: NodeKind::Line,
        width: 0.0,
        height: 40.0,
        strokes: vec![Stroke {
            paint: solid_black(),
            weight: 2.0,
            align: StrokeAlign::Center,
            cap: StrokeCap::Round,
            join: StrokeJoin::Miter,
            miter_limit: 4.0,
            dash_pattern: Vec::new(),
        }],
        stroke_look: Some(Box::new(StrokeLook {
            width_points: vec![wp(0.0, 5.0, 5.0, 0), wp(1.0, 5.0, 5.0, 0)],
            dynamic: None,
            stroke_seed: None,
        })),
        ..NodeRecord::default()
    };
    line.normalize();

    // Vertical line 0x40, weight 2, round cap (inset=1), ascent 5 (radius=10) reaches y=-9..49.
    let bounds = stroked_box(&line, [0.0, 0.0, 0.0, 40.0], false);
    assert!(
        bounds[1] <= -9.0 + 1e-3,
        "top must reach -9, got {}",
        bounds[1]
    );
    assert!(
        bounds[3] >= 49.0 - 1e-3,
        "bottom must reach 49, got {}",
        bounds[3]
    );

    // Compare standalone export of the line alone against the matching crop from a padded board.
    let (ox, oy) = (30.0_f32, 30.0_f32);
    let mut placed = line.clone();
    placed.id = NodeId::new("placed-vline");
    (placed.transform.m02, placed.transform.m12) = (ox, oy);
    let board = NodeRecord {
        id: NodeId::new("board"),
        name: "board".to_owned(),
        kind: NodeKind::Frame,
        is_artboard: true,
        width: 80.0,
        height: 100.0,
        children: vec![placed.id.clone()],
        ..NodeRecord::default()
    };
    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(line.id.clone(), line.clone());
    doc.nodes.insert(board.id.clone(), board.clone());
    doc.nodes.insert(placed.id.clone(), placed);

    let resolved = ResolvedView::default();
    let noop = Noop;
    let assets = NoAssets;
    let rast = Rasterizer::new(&doc, &resolved, &assets, &noop, &noop);
    let opts = RasterOptions {
        scale: 1.0,
        backend: RenderBackend::Cpu,
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget: RequestMemoryBudget::new(16 * 1024 * 1024),
        ..RasterOptions::default()
    };
    let alone = rast.render_node(&line.id, &opts).unwrap();
    let full = rast.render_node(&board.id, &opts).unwrap();
    let crop = resolve_standalone_target(&doc, &resolved, &line.id)
        .unwrap()
        .crop_bounds;

    // Verify no ink on the padded board lies outside the standalone export's crop box.
    let (cx0, cy0) = ((ox + crop.0).floor() as i32, (oy + crop.1).floor() as i32);
    let (cw, ch) = (alone.image.width as i32, alone.image.height as i32);
    let bw = full.image.width as i32;
    let bh = full.image.height as i32;
    for y in 0..bh {
        for x in 0..bw {
            let i = ((y * bw + x) * 4) as usize;
            let px = &full.image.pixels[i..i + 4];
            let inside = x >= cx0 && x < cx0 + cw && y >= cy0 && y < cy0 + ch;
            if inside {
                let ai = (((y - cy0) * cw + (x - cx0)) * 4) as usize;
                assert_eq!(
                    &alone.image.pixels[ai..ai + 4],
                    px,
                    "standalone pixel differed from padded board at ({x}, {y})"
                );
            } else {
                assert_eq!(
                    px,
                    &[255, 255, 255, 255],
                    "ink clipped outside standalone export box at board ({x}, {y}), crop={crop:?}"
                );
            }
        }
    }
}

#[cfg(feature = "gpu")]
#[test]
fn variable_width_strokes_with_shadow_match_between_whole_frame_and_slices() {
    use crate::ir::{BlurLook, FigmaRounding};
    use crate::raster::display_list::record_node_display_list;
    use crate::raster::gpu::ForcedSlices;
    use crate::raster::gpu::device::GpuContext;
    use crate::raster::gpu::device::TexturePool;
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
    let mut peak = wp_vector(
        "M 0 24 L 220 24",
        24.0,
        vec![
            wp(0.0, 0.0, 0.0, 0),
            wp(0.5, 1.0, 1.0, 0),
            wp(1.0, 0.0, 0.0, 0),
        ],
    )
    .1;
    peak.id = NodeId::new("peak");
    peak.width = 220.0;
    (peak.transform.m02, peak.transform.m12) = (20.0, 96.0);
    peak.effects.push(Effect {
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
        color_token: None,
    });
    let mut curve = wp_vector(
        "M 0 80 C 20 -20 50 -20 50 40 C 50 100 80 100 96 10",
        12.0,
        vec![wp(0.0, 0.0, 0.0, 0), wp(1.0, 1.0, 1.0, 0)],
    )
    .1;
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
        children: vec![peak.id.clone(), curve.id.clone()],
        ..NodeRecord::default()
    };
    let mut doc = AkDesignDocument::default();
    doc.nodes.insert(board.id.clone(), board.clone());
    doc.nodes.insert(peak.id.clone(), peak);
    doc.nodes.insert(curve.id.clone(), curve);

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
        budget: budget.clone(),
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    let (dl, _) = record_node_display_list(
        inputs,
        &target_spec,
        Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        Some(1.0),
    )
    .unwrap();

    let mut pipes = GpuPipelines::new(&ctx.device);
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

    let mut render = |ctx: &mut GpuContext,
                      pool: &mut _,
                      images: &mut GpuImageCache,
                      forced: Option<ForcedSlices>| {
        ctx.forced_slices = forced;
        let mut diags = Vec::new();
        let res = GpuReplayResources {
            ctx,
            pipes: &mut pipes,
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

#[test]
fn widening_round_cap_bounds_hold_cap_bulge_on_line_and_vector() {
    let points = vec![wp(0.0, 0.25, 0.25, 0), wp(1.0, 1.0, 1.0, 0)];
    let (doc, mut node) = wp_vector("M 0 0 L 16 0", 16.0, points);
    node.width = 16.0;
    node.height = 0.0;
    node.strokes[0].cap = StrokeCap::Round;
    let mut doc = doc;
    doc.nodes.insert(node.id.clone(), node.clone());

    let (dl, _) = record(&doc, &node);
    let outline = match dl.commands.as_slice() {
        [PaintCmd::FillPath { path, .. }] => dl.path(*path).expect("outline path"),
        other => panic!("expected FillPath, got {other:?}"),
    };
    let [ox0, oy0, ox1, oy1] = outline.bounds;
    let vbox = stroked_box(&node, [0.0, 0.0, 16.0, 0.0], false);
    assert!(
        vbox[0] <= ox0 && vbox[1] <= oy0 && vbox[2] >= ox1 && vbox[3] >= oy1,
        "vector stroked_box {vbox:?} must enclose outline bounds {:?}",
        outline.bounds
    );

    let mut line = node.clone();
    line.kind = NodeKind::Line;
    line.width = 32.0;
    line.vector = None;
    let mut ldoc = AkDesignDocument::default();
    ldoc.nodes.insert(line.id.clone(), line.clone());
    let (ldl, _) = record(&ldoc, &line);
    let lout = match ldl.commands.as_slice() {
        [PaintCmd::FillPath { path, .. }] => ldl.path(*path).expect("line outline"),
        other => panic!("expected FillPath, got {other:?}"),
    };
    let [lx0, ly0, lx1, ly1] = lout.bounds;
    let lbox = stroked_box(&line, [0.0, 0.0, 32.0, 0.0], false);
    assert!(
        lbox[0] <= lx0 && lbox[1] <= ly0 && lbox[2] >= lx1 && lbox[3] >= ly1,
        "line stroked_box {lbox:?} must enclose outline bounds {:?}",
        lout.bounds
    );
}

#[test]
fn diagonal_widening_round_cap_is_not_cropped_on_standalone_export() {
    use crate::raster::transforms::resolve_standalone_target;
    use crate::raster::{RasterOptions, Rasterizer, RenderBackend};

    let d = 100.0_f32 * std::f32::consts::FRAC_1_SQRT_2;
    let points = vec![wp(0.0, 0.5, 0.5, 0), wp(1.0, 1.0, 1.0, 0)];
    let (mut doc, mut vec_node) = wp_vector(&format!("M 0 0 L {d} {d}"), 100.0, points);
    vec_node.id = NodeId::new("diag-vec");
    vec_node.width = d;
    vec_node.height = d;
    vec_node.strokes[0].cap = StrokeCap::Round;
    vec_node.strokes[0].join = StrokeJoin::Bevel;
    doc.nodes.insert(vec_node.id.clone(), vec_node.clone());

    let (dl, _) = record(&doc, &vec_node);
    let outline = match dl.commands.as_slice() {
        [PaintCmd::FillPath { path, .. }] => dl.path(*path).expect("outline path"),
        other => panic!("expected FillPath, got {other:?}"),
    };
    let [ox0, oy0, ox1, oy1] = outline.bounds;
    let vbox = stroked_box(&vec_node, [0.0, 0.0, d, d], false);
    assert!(
        vbox[0] <= ox0 && vbox[1] <= oy0 && vbox[2] >= ox1 && vbox[3] >= oy1,
        "diagonal vector stroked_box {vbox:?} must enclose outline bounds {:?}",
        outline.bounds
    );

    let (ox, oy) = (150.0_f32, 150.0_f32);
    let mut placed = vec_node.clone();
    placed.id = NodeId::new("placed-diag-vec");
    (placed.transform.m02, placed.transform.m12) = (ox, oy);
    let board = NodeRecord {
        id: NodeId::new("board"),
        name: "board".to_owned(),
        kind: NodeKind::Frame,
        is_artboard: true,
        width: 420.0,
        height: 420.0,
        children: vec![placed.id.clone()],
        ..NodeRecord::default()
    };
    doc.nodes.insert(board.id.clone(), board);
    doc.nodes.insert(placed.id.clone(), placed);

    let resolved = ResolvedView::default();
    let noop = Noop;
    let assets = NoAssets;
    let rast = Rasterizer::new(&doc, &resolved, &assets, &noop, &noop);
    let opts = RasterOptions {
        scale: 1.0,
        backend: RenderBackend::Cpu,
        background: Some(ColorRgba::new(1.0, 1.0, 1.0, 1.0)),
        budget: RequestMemoryBudget::new(32 * 1024 * 1024),
        ..RasterOptions::default()
    };
    let alone = rast.render_node(&vec_node.id, &opts).unwrap();
    let full = rast.render_node(&NodeId::new("board"), &opts).unwrap();
    let crop = resolve_standalone_target(&doc, &resolved, &vec_node.id)
        .unwrap()
        .crop_bounds;
    let (cx0, cy0) = ((ox + crop.0).floor() as i32, (oy + crop.1).floor() as i32);
    let (cw, ch) = (alone.image.width as i32, alone.image.height as i32);
    let (bw, bh) = (full.image.width as i32, full.image.height as i32);
    for y in 0..bh {
        for x in 0..bw {
            let i = ((y * bw + x) * 4) as usize;
            let px = &full.image.pixels[i..i + 4];
            let inside = x >= cx0 && x < cx0 + cw && y >= cy0 && y < cy0 + ch;
            if !inside {
                assert_eq!(
                    px,
                    &[255, 255, 255, 255],
                    "diagonal widening round cap clipped at board ({x}, {y}), crop={crop:?}"
                );
            }
        }
    }
}

#[test]
fn widening_square_cap_bounds_hold_flared_corners_on_line_and_diagonal_vector() {
    let points = vec![wp(0.0, 0.25, 0.25, 0), wp(1.0, 1.0, 1.0, 0)];
    let mut line = wp_vector("M 0 0 L 32 0", 16.0, points.clone()).1;
    line.kind = NodeKind::Line;
    line.width = 32.0;
    line.height = 0.0;
    line.vector = None;
    line.strokes[0].cap = StrokeCap::Square;
    let mut ldoc = AkDesignDocument::default();
    ldoc.nodes.insert(line.id.clone(), line.clone());
    let (ldl, _) = record(&ldoc, &line);
    let lout = match ldl.commands.as_slice() {
        [PaintCmd::FillPath { path, .. }] => ldl.path(*path).expect("line outline"),
        other => panic!("expected FillPath, got {other:?}"),
    };
    let [lx0, ly0, lx1, ly1] = lout.bounds;
    let lbox = stroked_box(&line, [0.0, 0.0, 32.0, 0.0], false);
    assert!(
        lbox[0] <= lx0 && lbox[1] <= ly0 && lbox[2] >= lx1 && lbox[3] >= ly1,
        "line stroked_box {lbox:?} must enclose flared square cap bounds {:?}",
        lout.bounds
    );

    let d = 32.0_f32 * std::f32::consts::FRAC_1_SQRT_2;
    let (mut doc, mut vec_node) = wp_vector(&format!("M 0 0 L {d} {d}"), 16.0, points);
    vec_node.id = NodeId::new("diag-sq-vec");
    vec_node.width = d;
    vec_node.height = d;
    vec_node.strokes[0].cap = StrokeCap::Square;
    vec_node.strokes[0].join = StrokeJoin::Bevel;
    doc.nodes.insert(vec_node.id.clone(), vec_node.clone());
    let (dl, _) = record(&doc, &vec_node);
    let outline = match dl.commands.as_slice() {
        [PaintCmd::FillPath { path, .. }] => dl.path(*path).expect("outline path"),
        other => panic!("expected FillPath, got {other:?}"),
    };
    let [ox0, oy0, ox1, oy1] = outline.bounds;
    let vbox = stroked_box(&vec_node, [0.0, 0.0, d, d], false);
    assert!(
        vbox[0] <= ox0 && vbox[1] <= oy0 && vbox[2] >= ox1 && vbox[3] >= oy1,
        "diagonal vector stroked_box {vbox:?} must enclose flared square cap bounds {:?}",
        outline.bounds
    );
}
