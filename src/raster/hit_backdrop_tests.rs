use std::sync::Arc;
use std::time::Instant;

use tiny_skia::Pixmap;

use super::{HitGrid, UnprovenPart, UnprovenReason, hits_at};
use crate::assets::WorkspaceAssetStore;
use crate::ir::{
    AkDesignDocument, BlendMode, BlurLook, ColorRgba, CornerRadii, FigmaRounding, MaskKind, NodeId,
    NodeKind, NodeRecord, OccurrenceId, PageMeta, Paint, PaintKind, RenderBackend, ResolvedView,
    Transform2D,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::RasterOptions;
use crate::raster::coverage::Passes;
use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend, TextureSourceMemo};
use crate::raster::display_list::{
    BgBlurSpec, ClipScopeId, DisplayList, DisplayListBuilder, GlassSpec, MAX_FRAME_METADATA_BYTES,
    NodeNotes, PaintCmd, PathData, PathFillRule, PathId, RecordContext, RecordInputs,
    ResolvedPaint, RoundedOutline, TextureSpec, record_page_frame, record_scene,
};
use crate::raster::exact::PASS_COUNT;
use crate::raster::exact::glass::GlassParams;
use crate::raster::frame::{FrameHead, render_frame};
use crate::raster::pattern_picture::PatternCell;
use crate::raster::supersample::set_up_replay;
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

const MIB: usize = 1024 * 1024;
const CANVAS: [f32; 4] = [0.0, 0.0, 40.0, 40.0];
const WHITE: ColorRgba = ColorRgba {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 1.0,
};
const RED: ColorRgba = ColorRgba {
    r: 1.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};
const BLUE: ColorRgba = ColorRgba {
    r: 0.0,
    g: 0.0,
    b: 1.0,
    a: 1.0,
};

fn rect_node(id: &str, [x, y, w, h]: [f32; 4], color: ColorRgba) -> NodeRecord {
    let mut transform = Transform2D::identity();
    (transform.m02, transform.m12) = (x, y);
    NodeRecord {
        id: NodeId::new(id),
        name: id.to_owned(),
        kind: NodeKind::Rectangle,
        transform,
        width: w,
        height: h,
        fills: vec![Paint {
            visible: true,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            kind: PaintKind::Solid {
                color,
                token_ref: None,
            },
        }],
        ..NodeRecord::default()
    }
}

fn build_with_ctx(
    nodes: Vec<NodeRecord>,
    crop: [f32; 4],
    background: Option<ColorRgba>,
    build: impl FnOnce(&mut RecordContext<'_>),
) -> DisplayList {
    let doc = AkDesignDocument {
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        pages: vec![PageMeta {
            id: NodeId::new("page"),
            name: "page".to_owned(),
            background,
            background_token: None,
            root_children: Vec::new(),
        }],
        ..AkDesignDocument::default()
    };
    let resolved = ResolvedView::default();
    let (shaper, icons) = (CosmicTextShaper::new(), LucideIconResolver::new());
    let inputs = RecordInputs {
        doc: &doc,
        resolved: &resolved,
        shaper: &shaper,
        icons: &icons,
        prepared: None,
        cosmic_shaper: None,
        limits: DesignLimits::default(),
        budget: RequestMemoryBudget::new(16 * MIB),
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    let mut ctx = RecordContext::new(inputs, crop, background).unwrap();
    build(&mut ctx);
    ctx.finish_with_diagnostics().0
}

fn record_named(ctx: &mut RecordContext<'_>, name: &str) {
    let occ = OccurrenceId::new(name);
    let src = NodeId::new(name);
    record_scene::record_node_subtree(ctx, &occ, &src, Transform2D::identity(), None, None)
        .unwrap();
}

fn glass_spec(path: PathId) -> GlassSpec {
    GlassSpec {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        params: GlassParams {
            size: [24.0, 24.0],
            corner_radii: [0.0; 4],
            depth: 4.0,
            refraction: 0.5,
            dispersion: 0.0,
            light: 0.2,
            angle_deg: 45.0,
            frost: 2.0,
            bevel: 1.0,
            reflection: 0.1,
        },
        is_rounded_box: true,
    }
}

fn bg_blur_spec(path: PathId) -> BgBlurSpec {
    BgBlurSpec {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        radius: 4.0,
        is_rect: true,
        is_in_round_clip: false,
        cut: None,
        ink: None,
        clip_shadow: None,
    }
}

fn fill_cmd(path: PathId, color: ColorRgba) -> PaintCmd {
    PaintCmd::FillPath {
        path,
        fill_rule: PathFillRule::NonZero,
        transform: Transform2D::identity(),
        node_size: [40.0, 40.0],
        paint: ResolvedPaint::Solid(color),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    }
}

fn grid(pixel: [u32; 2], size: [u32; 2], halo_pad: u32) -> HitGrid {
    HitGrid {
        pixel,
        size,
        scale: 1.0,
        rounding: FigmaRounding::Export,
        look: BlurLook::DEFAULT,
        halo_pad,
    }
}

fn hit_names(list: &DisplayList, g: HitGrid) -> Vec<String> {
    let budget = RequestMemoryBudget::new(16 * MIB);
    let assets = WorkspaceAssetStore::new();
    let result = hits_at(list, g, 16, &assets, &budget).unwrap();
    assert_eq!(result.unproven, []);
    result
        .hits
        .into_iter()
        .map(|id| {
            list.nodes()[id.0 as usize]
                .occurrence_id
                .as_str()
                .to_owned()
        })
        .collect()
}

fn build_glass_alpha_mask_list(
    with_opaque_sibling: bool,
    background: Option<ColorRgba>,
) -> DisplayList {
    let nodes = vec![
        rect_node("sibling", CANVAS, RED),
        rect_node("masked_content", CANVAS, BLUE),
    ];
    build_with_ctx(nodes, CANVAS, background, |ctx| {
        let glass_rect = ctx
            .builder
            .push_path(PathData::rect([8.0, 8.0, 32.0, 32.0]))
            .unwrap();
        if with_opaque_sibling {
            record_named(ctx, "sibling");
        }
        ctx.builder
            .push_cmd(PaintCmd::PushMaskGroup {
                kind: MaskKind::Alpha,
                vector_mask: None,
            })
            .unwrap();
        ctx.builder
            .push_cmd(PaintCmd::Glass {
                spec: glass_spec(glass_rect),
                opacity: 1.0,
            })
            .unwrap();
        ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();
        record_named(ctx, "masked_content");
        ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
    })
}

#[test]
fn glass_inside_alpha_mask_over_opaque_sibling_and_bg_blur_luminance() {
    let over_sibling = build_glass_alpha_mask_list(true, None);
    assert_eq!(
        hit_names(&over_sibling, grid([20, 20], [40, 40], 8)),
        ["masked_content", "sibling"]
    );
    assert_eq!(
        hit_names(&over_sibling, grid([2, 2], [40, 40], 8)),
        ["sibling"]
    );

    let over_clear = build_glass_alpha_mask_list(false, None);
    assert!(hit_names(&over_clear, grid([20, 20], [40, 40], 8)).is_empty());

    let build_bg_blur_lum = |bg: Option<ColorRgba>| {
        build_with_ctx(
            vec![rect_node("lum_content", [8.0, 8.0, 24.0, 24.0], BLUE)],
            CANVAS,
            bg,
            |ctx| {
                let rect = ctx
                    .builder
                    .push_path(PathData::rect([8.0, 8.0, 32.0, 32.0]))
                    .unwrap();
                ctx.builder
                    .push_cmd(PaintCmd::PushMaskGroup {
                        kind: MaskKind::Luminance,
                        vector_mask: None,
                    })
                    .unwrap();
                ctx.builder
                    .push_cmd(PaintCmd::BackgroundBlur {
                        spec: bg_blur_spec(rect),
                        opacity: 1.0,
                    })
                    .unwrap();
                ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();
                record_named(ctx, "lum_content");
                ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
            },
        )
    };
    let with_white_bg = build_bg_blur_lum(Some(WHITE));
    assert_eq!(
        hit_names(&with_white_bg, grid([20, 20], [40, 40], 8)),
        ["lum_content"]
    );
    let with_no_bg = build_bg_blur_lum(None);
    assert!(hit_names(&with_no_bg, grid([20, 20], [40, 40], 8)).is_empty());
}

#[test]
fn ordinary_replay_with_backdrop_mask_keeps_pixels_and_peak_bytes() {
    let assets = WorkspaceAssetStore::new();
    let replay_once = |list: &DisplayList| -> (Vec<u8>, usize) {
        let budget = RequestMemoryBudget::new(16 * MIB);
        let mut backend = CpuTinySkiaBackend::new(&assets, budget.clone());
        let (whole_ts, eff_scale) = set_up_replay(
            &mut backend,
            list,
            1.0,
            2,
            FigmaRounding::Export,
            BlurLook::DEFAULT,
        );
        let mut target = Pixmap::new(80, 80).unwrap();
        let mut diags = Vec::new();
        let params = CpuReplayParams {
            viewport_ts: whole_ts,
            eff_scale,
            passes: Passes::One(0),
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        backend
            .replay_into_pixmap(list, &mut target, params, &mut diags)
            .unwrap();
        (target.data().to_vec(), budget.peak_bytes())
    };

    let list = build_glass_alpha_mask_list(true, None);
    let (pixels_before, peak_before) = replay_once(&list);
    assert_eq!(
        hit_names(&list, grid([20, 20], [40, 40], 8)),
        ["masked_content", "sibling"]
    );
    let (pixels_after, peak_after) = replay_once(&list);
    assert_eq!(pixels_before, pixels_after);
    assert_eq!(peak_before, peak_after);

    let head = FrameHead {
        size: [40.0, 40.0],
        background: None,
    };
    let opts = RasterOptions {
        backend: RenderBackend::Cpu,
        scale: 1.0,
        ..RasterOptions::default()
    };
    let frame = render_frame(head, &opts, &assets, || Ok(list), &|| 8).unwrap();
    let idx = ((20 * frame.image.width + 20) * 4) as usize;
    assert_eq!(frame.image.pixels[idx + 2], 255);
    assert_eq!(frame.image.pixels[idx + 3], 255);
}

#[test]
fn backdrop_mask_culled_empty_vs_malformed_error() {
    let assets = WorkspaceAssetStore::new();
    let budget = RequestMemoryBudget::new(8 * MIB);
    let tall = [0.0, 0.0, 40.0, 80.0];

    let list = build_with_ctx(
        vec![
            rect_node("bg", tall, RED),
            rect_node("low_content", tall, BLUE),
        ],
        tall,
        None,
        |ctx| {
            let low = ctx
                .builder
                .push_path(PathData::rect([8.0, 56.0, 32.0, 76.0]))
                .unwrap();
            record_named(ctx, "bg");
            ctx.builder
                .push_cmd(PaintCmd::PushIsolatedLayer {
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    layer_blur_radius: None,
                    bg_blurs: Vec::new(),
                    bounds_hint: Some([8.0, 56.0, 32.0, 76.0]),
                })
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::PushMaskGroup {
                    kind: MaskKind::Alpha,
                    vector_mask: None,
                })
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::Glass {
                    spec: glass_spec(low),
                    opacity: 1.0,
                })
                .unwrap();
            ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();
            record_named(ctx, "low_content");
            ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
            ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
        },
    );

    assert_eq!(hit_names(&list, grid([20, 2], [40, 80], 2)), ["bg"]);

    let mut backend = CpuTinySkiaBackend::new(&assets, budget);
    let (whole_ts, eff_scale) = set_up_replay(
        &mut backend,
        &list,
        1.0,
        2,
        FigmaRounding::Export,
        BlurLook::DEFAULT,
    );
    let mut band = Pixmap::new(80, 4).unwrap();
    let mut diags = Vec::new();
    let mut memo = TextureSourceMemo::new(&list);
    let params = CpuReplayParams {
        viewport_ts: whole_ts,
        eff_scale,
        passes: Passes::One(0),
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    assert!(
        backend
            .replay_mask_prefix_band_with_memo(
                &list,
                &mut band,
                params,
                0..2,
                1,
                &mut diags,
                &mut memo
            )
            .is_err()
    );
}

#[test]
fn backdrop_mask_inside_round_clip() {
    let list = build_with_ctx(
        vec![
            rect_node("sibling", CANVAS, RED),
            rect_node("masked", CANVAS, BLUE),
        ],
        CANVAS,
        None,
        |ctx| {
            let outline =
                RoundedOutline::new([32.0, 32.0], CornerRadii::uniform(12.0), 0.0).unwrap();
            let round_path = ctx
                .builder
                .push_rounded_path(
                    PathData::from_tiny_skia_path(&outline.path().unwrap()),
                    Some(outline),
                )
                .unwrap();
            let full = ctx.builder.push_path(PathData::rect(CANVAS)).unwrap();
            let shift = Transform2D {
                m02: 4.0,
                m12: 4.0,
                ..Transform2D::identity()
            };
            ctx.builder
                .push_cmd(PaintCmd::PushClip {
                    path: round_path,
                    fill_rule: PathFillRule::NonZero,
                    transform: shift,
                    inverted: false,
                })
                .unwrap();
            record_named(ctx, "sibling");
            ctx.builder
                .push_cmd(PaintCmd::PushMaskGroup {
                    kind: MaskKind::Alpha,
                    vector_mask: None,
                })
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::Glass {
                    spec: GlassSpec {
                        path: full,
                        fill_rule: PathFillRule::NonZero,
                        transform: Transform2D::identity(),
                        params: GlassParams {
                            size: [40.0, 40.0],
                            ..glass_spec(full).params
                        },
                        is_rounded_box: true,
                    },
                    opacity: 1.0,
                })
                .unwrap();
            ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();
            record_named(ctx, "masked");
            ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
            ctx.builder.push_cmd(PaintCmd::PopClip).unwrap();
        },
    );

    assert_eq!(
        hit_names(&list, grid([20, 20], [40, 40], 8)),
        ["masked", "sibling"]
    );
    assert!(hit_names(&list, grid([5, 5], [40, 40], 8)).is_empty());
}

#[test]
fn backdrop_mask_inside_blurred_layer_and_passthrough_group() {
    let blurred_list = build_with_ctx(
        vec![
            rect_node("inner_sibling", CANVAS, RED),
            rect_node("blurred_masked", CANVAS, BLUE),
        ],
        CANVAS,
        None,
        |ctx| {
            let gpath = ctx
                .builder
                .push_path(PathData::rect([8.0, 8.0, 32.0, 32.0]))
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::PushIsolatedLayer {
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    layer_blur_radius: Some(4.0),
                    bg_blurs: Vec::new(),
                    bounds_hint: Some([4.0, 4.0, 36.0, 36.0]),
                })
                .unwrap();
            record_named(ctx, "inner_sibling");
            ctx.builder
                .push_cmd(PaintCmd::PushMaskGroup {
                    kind: MaskKind::Alpha,
                    vector_mask: None,
                })
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::Glass {
                    spec: glass_spec(gpath),
                    opacity: 1.0,
                })
                .unwrap();
            ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();
            record_named(ctx, "blurred_masked");
            ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
            ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
        },
    );
    // The mask is not known there, so it hides nothing.
    for pixel in [[20, 20], [5, 5]] {
        let budget = RequestMemoryBudget::new(16 * MIB);
        let assets = WorkspaceAssetStore::new();
        let found = hits_at(
            &blurred_list,
            grid(pixel, [40, 40], 10),
            16,
            &assets,
            &budget,
        );
        let found = found.unwrap();
        assert_eq!(found.hits.len(), 2);
        let unproven = (
            UnprovenPart::Scope(ClipScopeId(0)),
            UnprovenReason::InEffectLayer,
        );
        assert_eq!(found.unproven, [unproven]);
    }

    let pt_list = build_with_ctx(
        vec![
            rect_node("below_pt", CANVAS, RED),
            rect_node("pt_masked", CANVAS, BLUE),
        ],
        CANVAS,
        None,
        |ctx| {
            let gpath = ctx
                .builder
                .push_path(PathData::rect([8.0, 8.0, 32.0, 32.0]))
                .unwrap();
            record_named(ctx, "below_pt");
            ctx.builder
                .push_cmd(PaintCmd::PushPassThroughLayer {
                    opacity: 0.5,
                    roi_scene_bounds: Some([4.0, 4.0, 36.0, 36.0]),
                })
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::PushMaskGroup {
                    kind: MaskKind::Alpha,
                    vector_mask: None,
                })
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::Glass {
                    spec: glass_spec(gpath),
                    opacity: 1.0,
                })
                .unwrap();
            ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();
            record_named(ctx, "pt_masked");
            ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
            ctx.builder.push_cmd(PaintCmd::PopPassThroughLayer).unwrap();
        },
    );
    assert_eq!(
        hit_names(&pt_list, grid([20, 20], [40, 40], 10)),
        ["pt_masked", "below_pt"]
    );
}

#[test]
fn phase_matches_full_2x_passes_for_pattern_texture_and_blurred_mask() {
    let budget = RequestMemoryBudget::new(16 * MIB);
    let assets = WorkspaceAssetStore::new();

    let mut cell_b = DisplayListBuilder::new([0.0, 0.0, 6.0, 6.0], None, budget.clone()).unwrap();
    let sq = cell_b
        .push_path(PathData::rect([0.0, 0.0, 3.0, 3.0]))
        .unwrap();
    cell_b.push_cmd(fill_cmd(sq, WHITE)).unwrap();
    let cell = Arc::new(PatternCell::new(
        cell_b.finish(),
        [6.0, 6.0],
        6.0,
        "pat".to_owned(),
    ));

    let list = build_with_ctx(
        vec![rect_node("target", CANVAS, WHITE)],
        CANVAS,
        None,
        |ctx| {
            let mask_rect = ctx
                .builder
                .push_path(PathData::rect([2.0, 2.0, 38.0, 38.0]))
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::PushMaskGroup {
                    kind: MaskKind::Alpha,
                    vector_mask: None,
                })
                .unwrap();
            let blur_idx = ctx
                .builder
                .push_cmd(PaintCmd::PushIsolatedLayer {
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    layer_blur_radius: Some(2.0),
                    bg_blurs: Vec::new(),
                    bounds_hint: None,
                })
                .unwrap();
            ctx.builder
                .mark_texture_layer(
                    blur_idx,
                    TextureSpec {
                        transform: Transform2D::identity(),
                        node_size: [40.0, 40.0],
                        noise_size: [4.0, 4.0],
                        radius: 2.0,
                        clip_to_shape: true,
                        seed: 7,
                    },
                )
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::FillPath {
                    path: mask_rect,
                    fill_rule: PathFillRule::NonZero,
                    transform: Transform2D::identity(),
                    node_size: [40.0, 40.0],
                    paint: ResolvedPaint::Pattern {
                        cell,
                        start: [0.0, 0.0],
                    },
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                })
                .unwrap();
            ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
            ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();
            record_named(ctx, "target");
            ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
        },
    );

    let mut full_backend = CpuTinySkiaBackend::new(&assets, budget);
    let (whole_ts, eff_scale) = set_up_replay(
        &mut full_backend,
        &list,
        1.0,
        2,
        FigmaRounding::Export,
        BlurLook::DEFAULT,
    );
    let mut full_passes = Vec::with_capacity(PASS_COUNT);
    let mut diags = Vec::new();
    let mut memo = TextureSourceMemo::new(&list);
    for pass in 0..PASS_COUNT {
        let mut pix = Pixmap::new(80, 80).unwrap();
        let params = CpuReplayParams {
            viewport_ts: whole_ts,
            eff_scale,
            passes: Passes::One(pass),
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        full_backend
            .replay_into_pixmap_with_memo(&list, &mut pix, params, &mut diags, &mut memo)
            .unwrap();
        full_passes.push(pix);
    }

    for pt in [
        [0, 0],
        [1, 1],
        [39, 0],
        [0, 39],
        [39, 39],
        [20, 20],
        [19, 21],
    ] {
        let any_full_sample = (0..PASS_COUNT).any(|pass| {
            (0..2).any(|ly| {
                (0..2).any(|lx| {
                    full_passes[pass]
                        .pixel(pt[0] * 2 + lx, pt[1] * 2 + ly)
                        .is_some_and(|p| p.alpha() > 0)
                })
            })
        });
        let hits = hit_names(&list, grid(pt, [40, 40], 8));
        assert_eq!(
            !hits.is_empty(),
            any_full_sample,
            "phase mismatch at pixel {pt:?}"
        );
    }
}

#[test]
fn large_screen_depth_1_reports_hit_work_and_stays_fast() {
    let icons = LucideIconResolver::new();
    let assets = WorkspaceAssetStore::new();
    let crop = [0.0, 0.0, 1440.0, 900.0];
    let mut nodes = Vec::with_capacity(1201);
    let mut child_ids = Vec::with_capacity(1200);
    for i in 0..1200_u32 {
        let name = format!("card_{i}");
        let col = (i % 40) as f32;
        let row = (i / 40) as f32;
        let mut r = rect_node(
            name.as_str(),
            [col * 36.0 + 2.0, row * 30.0 + 2.0, 32.0, 26.0],
            RED,
        );
        r.corner_radii = CornerRadii::uniform(4.0);
        child_ids.push(r.id.clone());
        nodes.push(r);
    }
    let root = NodeRecord {
        id: NodeId::new("root"),
        name: "root".to_owned(),
        kind: NodeKind::Frame,
        width: 1440.0,
        height: 900.0,
        children: child_ids,
        ..NodeRecord::default()
    };
    nodes.push(root);
    let doc = AkDesignDocument {
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        pages: vec![PageMeta {
            id: NodeId::new("page"),
            name: "page".to_owned(),
            background: None,
            background_token: None,
            root_children: vec![NodeId::new("root")],
        }],
        ..AkDesignDocument::default()
    };
    let resolved = ResolvedView::default();
    let shaper = CosmicTextShaper::new();
    let inputs = RecordInputs {
        doc: &doc,
        resolved: &resolved,
        shaper: &shaper,
        icons: &icons,
        prepared: None,
        cosmic_shaper: Some(&shaper),
        limits: DesignLimits::default(),
        budget: RequestMemoryBudget::new(64 * MIB),
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    let roots = [(OccurrenceId::new("root"), NodeId::new("root"))];
    let metadata = RequestMemoryBudget::new(MAX_FRAME_METADATA_BYTES);
    let (list, _) =
        record_page_frame(inputs, &roots, crop, None, NodeNotes::Provenance, &metadata).unwrap();

    let budget = RequestMemoryBudget::new(32 * MIB);
    let t0 = Instant::now();
    let result = hits_at(&list, grid([730, 460], [1440, 900], 0), 1, &assets, &budget).unwrap();
    let (hits, work) = (result.hits, result.work);
    let elapsed = t0.elapsed();
    assert_eq!(hits.len(), 1);
    assert_eq!(work.candidates, 1);
    assert_eq!(work.drawn, 4);
    assert!(work.scanned < list.commands.len());
    eprintln!(
        "large_screen_depth_1: elapsed={elapsed:?} cmds={} work={work:?}",
        list.commands.len()
    );
}

#[test]
#[ignore]
fn bench_material3_screen_depth_1() {
    let path = std::path::Path::new("/tmp/figma-oracle/material3/source.fig");
    let (bytes, target_id) = if path.exists() {
        (std::fs::read(path).unwrap(), "50723:10929")
    } else {
        (
            crate::fixtures::openpencil_golden_fig_bytes().to_vec(),
            "0:1",
        )
    };
    let limits = DesignLimits::hard_max();
    let (doc, raw_assets) = crate::kiwi::import_fig_with_limits(&bytes, &limits).unwrap();
    let assets = WorkspaceAssetStore::from_asset_store(raw_assets);
    let shaper = CosmicTextShaper::new();
    let icons = LucideIconResolver::new();
    let resolved =
        crate::engine::resolve_document_view(&doc, None, None, &shaper, &limits).unwrap();
    let target =
        crate::raster::resolve_standalone_target(&doc, &resolved, &NodeId::new(target_id)).unwrap();
    let inputs = RecordInputs {
        doc: &doc,
        resolved: &resolved,
        shaper: &shaper,
        icons: &icons,
        prepared: None,
        cosmic_shaper: Some(&shaper),
        limits,
        budget: RequestMemoryBudget::new(512 * MIB),
        emoji: crate::ir::EmojiSource::Auto,
        font_dirs: &[],
    };
    let (list, _) =
        crate::raster::display_list::record_node_display_list(inputs, &target, None, Some(1.0))
            .unwrap();
    let [x0, y0, x1, y1] = list.crop_bounds;
    let w = (x1 - x0).ceil().max(1.0) as u32;
    let h = (y1 - y0).ceil().max(1.0) as u32;
    let g = grid([w / 2, h / 2], [w, h], 0);
    let budget = RequestMemoryBudget::new(128 * MIB);
    let mut times = Vec::new();
    let mut last_work = super::HitWork::default();
    let mut last_hits = Vec::new();
    for _ in 0..7 {
        let t0 = Instant::now();
        let result = hits_at(&list, g, 1, &assets, &budget).unwrap();
        times.push(t0.elapsed());
        last_work = result.work;
        last_hits = result.hits;
    }
    times.sort();
    eprintln!(
        "bench_material3({target_id}): size={w}x{h} nodes={} cmds={} median={:?} hits={:?} work={last_work:?}",
        list.nodes().len(),
        list.commands.len(),
        times[times.len() / 2],
        last_hits,
    );
}
