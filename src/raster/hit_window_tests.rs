use super::{HitGrid, HitState, HitWork, SampleSet, hits_at};
use crate::assets::WorkspaceAssetStore;
use crate::ir::{
    AkDesignDocument, BlendMode, BlurLook, BooleanOp, ColorRgba, FigmaRounding, MaskKind, NodeId,
    NodeKind, NodeRecord, OccurrenceId, PageMeta, Paint, PaintKind, RenderBackend, ResolvedView,
    StrokeAlign, Transform2D,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::RasterOptions;
use crate::raster::cpu::CpuTinySkiaBackend;
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, ClipScopeId, DisplayList, GlassSpec, PaintCmd, PathData, PathFillRule,
    Probe, ProbeOutcome, ProgressiveBlurSpec, RecordContext, RecordInputs, ResolvedPaint,
    TextureSpec, record_scene,
};
use crate::raster::exact::glass::GlassParams;
use crate::raster::frame::{FrameHead, render_frame};
use crate::raster::supersample::set_up_replay;
use crate::raster::surface::alloc_budgeted_pixmap;
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};

const MIB: usize = 1024 * 1024;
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
const HALF_BLACK: ColorRgba = ColorRgba {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.5,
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

fn build_list(
    nodes: Vec<NodeRecord>,
    crop: [f32; 4],
    build: impl FnOnce(&mut RecordContext<'_>),
) -> DisplayList {
    let doc = AkDesignDocument {
        nodes: nodes.into_iter().map(|n| (n.id.clone(), n)).collect(),
        pages: vec![PageMeta {
            id: NodeId::new("page"),
            name: "page".to_owned(),
            background: None,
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
    };
    let mut ctx = RecordContext::new(inputs, crop, None).unwrap();
    build(&mut ctx);
    ctx.finish_with_diagnostics().0
}

fn record_named(ctx: &mut RecordContext<'_>, name: &str) {
    let occ = OccurrenceId::new(name);
    let src = NodeId::new(name);
    record_scene::record_node_subtree(ctx, &occ, &src, Transform2D::identity(), None, None)
        .unwrap();
}

#[derive(Clone, Copy)]
enum OuterEffect {
    Blur,
    Progressive,
    Texture,
}

#[test]
fn backdrop_mask_inside_blur_progressive_and_texture_layers_sees_only_layer_surface() {
    let crop = [0.0, 0.0, 80.0, 80.0];
    let assets = WorkspaceAssetStore::new();
    let budget = RequestMemoryBudget::new(16 * MIB);

    for (label, effect, with_inner) in [
        ("blur-empty", OuterEffect::Blur, false),
        ("blur-inner", OuterEffect::Blur, true),
        ("progressive-empty", OuterEffect::Progressive, false),
        ("progressive-inner", OuterEffect::Progressive, true),
        ("texture-empty", OuterEffect::Texture, false),
        ("texture-inner", OuterEffect::Texture, true),
    ] {
        let mut nodes = vec![
            rect_node("bg", crop, WHITE),
            rect_node("content", [10.0, 10.0, 20.0, 20.0], RED),
        ];
        if with_inner {
            nodes.push(rect_node("inner", crop, WHITE));
        }
        let list = build_list(nodes, crop, |ctx| {
            record_named(ctx, "bg");
            let layer_blur_radius = match effect {
                OuterEffect::Blur => Some(12.0),
                OuterEffect::Progressive => Some(12.0),
                OuterEffect::Texture => None,
            };
            let layer_idx = ctx
                .builder
                .push_cmd(PaintCmd::PushIsolatedLayer {
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    layer_blur_radius,
                    bg_blurs: Vec::new(),
                    bounds_hint: Some(crop),
                })
                .unwrap();
            match effect {
                OuterEffect::Blur => {}
                OuterEffect::Progressive => {
                    ctx.builder
                        .mark_progressive_layer_blur(
                            layer_idx,
                            ProgressiveBlurSpec {
                                start_radius: 2.0,
                                end_radius: 12.0,
                                start: [0.0, 0.0],
                                end: [0.0, 80.0],
                            },
                        )
                        .unwrap();
                }
                OuterEffect::Texture => {
                    ctx.builder
                        .mark_texture_layer(
                            layer_idx,
                            TextureSpec {
                                noise_size: [4.0, 4.0],
                                radius: 8.0,
                                clip_to_shape: false,
                                transform: Transform2D::identity(),
                                node_size: [80.0, 80.0],
                                seed: 7,
                            },
                        )
                        .unwrap();
                }
            }
            if with_inner {
                record_named(ctx, "inner");
            }
            ctx.builder
                .push_cmd(PaintCmd::PushMaskGroup {
                    kind: MaskKind::Luminance,
                    vector_mask: None,
                })
                .unwrap();
            let mask_path = ctx
                .builder
                .push_path(PathData::rect([10.0, 10.0, 30.0, 30.0]))
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::BackgroundBlur {
                    spec: BgBlurSpec {
                        path: mask_path,
                        fill_rule: PathFillRule::NonZero,
                        transform: Transform2D::identity(),
                        radius: 10.0,
                        is_rect: true,
                        is_in_round_clip: false,
                        cut: None,
                        ink: None,
                    },
                    opacity: 1.0,
                })
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::FillPath {
                    path: mask_path,
                    fill_rule: PathFillRule::NonZero,
                    transform: Transform2D::identity(),
                    node_size: [20.0, 20.0],
                    paint: ResolvedPaint::Solid(HALF_BLACK),
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                })
                .unwrap();
            ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();
            record_named(ctx, "content");
            ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
            ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
        });

        let grid = HitGrid {
            pixel: [20, 20],
            size: [80, 80],
            scale: 1.0,
            rounding: FigmaRounding::Export,
            look: BlurLook::DEFAULT,
            halo_pad: 32,
        };
        let result = hits_at(&list, grid, usize::MAX, &assets, &budget).unwrap();
        assert!(result.unresolved_masks.is_empty(), "{label}");
        let names: Vec<String> = result
            .hits
            .iter()
            .map(|id| list.nodes()[id.0 as usize].node_id.as_str().to_owned())
            .collect();

        let frame = render_frame(
            FrameHead {
                size: [80.0, 80.0],
                background: None,
            },
            &RasterOptions {
                backend: RenderBackend::Cpu,
                scale: 1.0,
                ..RasterOptions::default()
            },
            &assets,
            || Ok(list),
            &|| 32,
        )
        .unwrap();
        let px_off = ((20 * frame.image.width + 20) * 4) as usize;
        let rgba = [
            frame.image.pixels[px_off],
            frame.image.pixels[px_off + 1],
            frame.image.pixels[px_off + 2],
            frame.image.pixels[px_off + 3],
        ];

        if with_inner {
            assert_eq!(names, ["content", "inner", "bg"], "{label}");
            assert!(
                rgba[0] > rgba[1],
                "{label}: expected red tint from masked content, got {rgba:?}"
            );
        } else {
            assert_eq!(names, ["bg"], "{label}");
            assert_eq!(rgba, [255, 255, 255, 255], "{label}: expected pure white");
        }
    }
}

fn compare_windowed_and_full_band(list: &DisplayList, size: [u32; 2], pixels: &[[u32; 2]]) {
    let assets = WorkspaceAssetStore::new();
    let budget = RequestMemoryBudget::new(32 * MIB);
    let canvas_scene = list.crop_bounds;

    for &pixel in pixels {
        let g = HitGrid {
            pixel,
            size,
            scale: 1.0,
            rounding: FigmaRounding::Export,
            look: BlurLook::DEFAULT,
            halo_pad: 32,
        };
        let mut backend = CpuTinySkiaBackend::new(&assets, budget.clone());
        let (whole_ts, eff_scale) =
            set_up_replay(&mut backend, list, g.scale, 2, g.rounding, g.look);
        let (mut mini_2x2, _mini_res) = alloc_budgeted_pixmap(&budget, 2, 2).unwrap();
        let mut unresolved = Vec::new();
        let mut work = HitWork::default();

        // Compare every clip/mask scope between windowed replay and full-band replay.
        for scope_idx in 0..list.clip_scopes().len() {
            let scope_id = ClipScopeId(scope_idx as u32);
            let outcome = list
                .probe(
                    Probe::Scope {
                        scope: scope_id,
                        canvas: canvas_scene,
                    },
                    &budget,
                )
                .unwrap();
            let mut state = HitState {
                list,
                grid: g,
                whole_ts,
                eff_scale,
                canvas_scene,
                budget: &budget,
                backend: &mut backend,
                mini_2x2: &mut mini_2x2,
                scope_cache: vec![None; list.clip_scopes().len()],
                unresolved_masks: &mut unresolved,
                work: &mut work,
            };
            match outcome {
                ProbeOutcome::NoSurface => {}
                ProbeOutcome::List(probe_list) => {
                    state.backend.hit_full_canvas = Some([size[0] * 2, size[1] * 2]);
                    let windowed = state.replay_standalone_window(&probe_list).unwrap();
                    state.backend.hit_full_canvas = None;
                    let full_band = state
                        .replay_standalone_band_for_test(&probe_list, g.halo_pad)
                        .unwrap();
                    assert_eq!(
                        windowed, full_band,
                        "standalone scope {scope_idx} at pixel {pixel:?} diverged"
                    );
                }
                ProbeOutcome::BackdropMask { prefix } => {
                    state.backend.hit_full_canvas = Some([size[0] * 2, size[1] * 2]);
                    let windowed = state
                        .replay_backdrop_mask_window(prefix.end as usize)
                        .unwrap()
                        .expect("expected resolved backdrop mask");
                    state.backend.hit_full_canvas = None;
                    let full_band = state
                        .replay_backdrop_mask_band_for_test(prefix.end as usize)
                        .unwrap();
                    assert_eq!(
                        windowed, full_band,
                        "backdrop scope {scope_idx} at pixel {pixel:?} diverged"
                    );
                }
            }
        }
    }
}

#[test]
fn windowed_samples_equal_full_band_samples_across_effects() {
    let crop = [0.0, 0.0, 80.0, 80.0];
    let sample_pixels = [
        [8, 8],
        [10, 10],
        [15, 20],
        [20, 20],
        [29, 29],
        [32, 20],
        [45, 45],
    ];

    // 1. Standalone blurred alpha mask.
    let blurred_mask = build_list(vec![rect_node("content", crop, RED)], crop, |ctx| {
        ctx.builder
            .push_cmd(PaintCmd::PushMaskGroup {
                kind: MaskKind::Alpha,
                vector_mask: None,
            })
            .unwrap();
        ctx.builder
            .push_cmd(PaintCmd::PushIsolatedLayer {
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                layer_blur_radius: Some(8.0),
                bg_blurs: Vec::new(),
                bounds_hint: Some([10.0, 10.0, 30.0, 30.0]),
            })
            .unwrap();
        let p = ctx
            .builder
            .push_path(PathData::rect([10.0, 10.0, 30.0, 30.0]))
            .unwrap();
        ctx.builder
            .push_cmd(PaintCmd::FillPath {
                path: p,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [20.0, 20.0],
                paint: ResolvedPaint::Solid(WHITE),
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            })
            .unwrap();
        ctx.builder.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
        ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();
        record_named(ctx, "content");
        ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
    });
    compare_windowed_and_full_band(&blurred_mask, [80, 80], &sample_pixels);

    // 2. Backdrop luminance mask with backdrop-blur.
    let backdrop_blur_mask = build_list(
        vec![
            rect_node("bg", [0.0, 0.0, 35.0, 80.0], WHITE),
            rect_node("content", crop, RED),
        ],
        crop,
        |ctx| {
            record_named(ctx, "bg");
            ctx.builder
                .push_cmd(PaintCmd::PushMaskGroup {
                    kind: MaskKind::Luminance,
                    vector_mask: None,
                })
                .unwrap();
            let p = ctx
                .builder
                .push_path(PathData::rect([10.0, 10.0, 50.0, 50.0]))
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::BackgroundBlur {
                    spec: BgBlurSpec {
                        path: p,
                        fill_rule: PathFillRule::NonZero,
                        transform: Transform2D::identity(),
                        radius: 8.0,
                        is_rect: true,
                        is_in_round_clip: false,
                        cut: None,
                        ink: None,
                    },
                    opacity: 1.0,
                })
                .unwrap();
            ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();
            record_named(ctx, "content");
            ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
        },
    );
    compare_windowed_and_full_band(&backdrop_blur_mask, [80, 80], &sample_pixels);

    // 3. Backdrop alpha mask with Glass.
    let glass_mask = build_list(
        vec![
            rect_node("bg", [0.0, 0.0, 40.0, 80.0], WHITE),
            rect_node("content", crop, RED),
        ],
        crop,
        |ctx| {
            record_named(ctx, "bg");
            ctx.builder
                .push_cmd(PaintCmd::PushMaskGroup {
                    kind: MaskKind::Alpha,
                    vector_mask: None,
                })
                .unwrap();
            let p = ctx
                .builder
                .push_path(PathData::rect([10.0, 10.0, 40.0, 40.0]))
                .unwrap();
            ctx.builder
                .push_cmd(PaintCmd::Glass {
                    spec: GlassSpec {
                        path: p,
                        fill_rule: PathFillRule::NonZero,
                        transform: Transform2D::identity(),
                        params: GlassParams {
                            size: [30.0, 30.0],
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
                    },
                    opacity: 1.0,
                })
                .unwrap();
            ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();
            record_named(ctx, "content");
            ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
        },
    );
    compare_windowed_and_full_band(&glass_mask, [80, 80], &sample_pixels);

    // 4. Stroked Boolean (Inside, Outside, Center): tiled mini-2x2 matches full-band exact samples.
    let assets = WorkspaceAssetStore::new();
    let budget = RequestMemoryBudget::new(16 * MIB);
    for align in [
        StrokeAlign::Inside,
        StrokeAlign::Outside,
        StrokeAlign::Center,
    ] {
        let stroked_bool = build_list(Vec::new(), crop, |ctx| {
            let p1 = ctx
                .builder
                .push_path(PathData::rect([16.0, 16.0, 44.0, 44.0]))
                .unwrap();
            let p2 = ctx
                .builder
                .push_path(PathData::rect([24.0, 24.0, 36.0, 36.0]))
                .unwrap();
            let expr = BooleanExpr::Combine {
                op: BooleanOp::Subtract,
                children: vec![
                    BooleanExpr::Leaf {
                        path: p1,
                        fill_rule: PathFillRule::NonZero,
                        transform: Transform2D::identity(),
                    },
                    BooleanExpr::Leaf {
                        path: p2,
                        fill_rule: PathFillRule::NonZero,
                        transform: Transform2D::identity(),
                    },
                ],
            };
            let bool_id = ctx.builder.push_boolean(expr).unwrap();
            ctx.builder
                .push_cmd(PaintCmd::StrokeBoolean {
                    bool_id,
                    transform: Transform2D::identity(),
                    node_size: [40.0, 40.0],
                    weight: 6.0,
                    align,
                    paint: ResolvedPaint::Solid(WHITE),
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                })
                .unwrap();
        });
        for &pixel in &[
            [11, 20],
            [15, 20],
            [18, 20],
            [22, 20],
            [25, 25],
            [30, 30],
            [45, 45],
        ] {
            let g = HitGrid {
                pixel,
                size: [80, 80],
                scale: 1.0,
                rounding: FigmaRounding::Export,
                look: BlurLook::DEFAULT,
                halo_pad: 16,
            };
            let mut backend = CpuTinySkiaBackend::new(&assets, budget.clone());
            let (whole_ts, eff_scale) =
                set_up_replay(&mut backend, &stroked_bool, g.scale, 2, g.rounding, g.look);
            let (mut mini_2x2, _mini_res) = alloc_budgeted_pixmap(&budget, 2, 2).unwrap();
            let mut unresolved = Vec::new();
            let mut work = HitWork::default();
            let mut state = HitState {
                list: &stroked_bool,
                grid: g,
                whole_ts,
                eff_scale,
                canvas_scene: crop,
                budget: &budget,
                backend: &mut backend,
                mini_2x2: &mut mini_2x2,
                scope_cache: Vec::new(),
                unresolved_masks: &mut unresolved,
                work: &mut work,
            };
            state.backend.hit_full_canvas = Some([160, 160]);
            let tiled: SampleSet = state.replay_mini_2x2(&stroked_bool).unwrap();
            state.backend.hit_full_canvas = None;
            let full_band: SampleSet = state
                .replay_standalone_band_for_test(&stroked_bool, 16)
                .unwrap();
            assert_eq!(
                tiled, full_band,
                "StrokeBoolean {align:?} at pixel {pixel:?} diverged"
            );
        }
    }
}
