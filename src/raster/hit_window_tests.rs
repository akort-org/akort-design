use tiny_skia::Transform;

use super::replay::ProbeSource;
use super::window::{ProbeWindow, probe_window};
use super::{
    HitGrid, HitState, HitWork, UnprovenPart, UnprovenReason, hits_at, may_have_hit_surface,
};
use crate::assets::WorkspaceAssetStore;
use crate::ir::{
    AkDesignDocument, BlendMode, BlurLook, BooleanOp, ColorRgba, FigmaRounding, MaskKind, NodeId,
    NodeKind, NodeRecord, OccurrenceId, PageMeta, Paint, PaintKind, ResolvedView, StrokeAlign,
    Transform2D,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::cpu::CpuTinySkiaBackend;
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, ClipScopeId, DisplayList, EffectSource, GlassSpec, PaintCmd, PathData,
    PathFillRule, Probe, ProbeOutcome, ProgressiveBlurSpec, RecordContext, RecordInputs,
    ResolvedPaint, TextureSpec, record_scene,
};
use crate::raster::exact::glass::GlassParams;
use crate::raster::supersample::set_up_replay;
use crate::text_icons::{CosmicTextShaper, LucideIconResolver};
use crate::traits::AssetLookup;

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
fn backdrop_mask_inside_blur_progressive_and_texture_layers_is_unproven() {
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
                        clip_shadow: None,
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
        let names: Vec<&str> = (result.hits.iter())
            .map(|id| list.nodes()[id.0 as usize].node_id.as_str())
            .collect();
        let expected: &[&str] = if with_inner {
            &["content", "inner", "bg"]
        } else {
            &["content", "bg"]
        };
        assert_eq!(names, expected, "{label}");
        let mask = UnprovenPart::Scope(ClipScopeId(0));
        assert_eq!(
            result.unproven,
            [(mask, UnprovenReason::InEffectLayer)],
            "{label}"
        );
    }
}

#[derive(Debug, Default)]
pub(crate) struct PartCounts {
    pub(crate) exact: usize,
    /// Exact ones of which a sample is neither clear nor full, drawn on a part of the canvas: only these show a window that is too small.
    pub(crate) partly_covered_in_window: usize,
    pub(crate) unproven: usize,
}

/// Compares every scope and every shape of `list` with samples of the whole picture, at `pixels` and at some where that is partly covered.
pub(crate) fn check_against_full_picture(
    list: &DisplayList,
    grid: HitGrid,
    assets: &dyn AssetLookup,
    (label, pixels): (&str, &[[u32; 2]]),
    counts: &mut PartCounts,
) {
    let budget = RequestMemoryBudget::new(256 * MIB);
    let whole = ProbeWindow {
        origin: [0, 0],
        size: grid.size.map(|side| side * 2),
    };
    let mut backend = CpuTinySkiaBackend::new(assets, budget.clone());
    let (whole_ts, eff_scale) =
        set_up_replay(&mut backend, list, grid.scale, 2, grid.rounding, grid.look);
    let mut work = HitWork::default();
    let mut state = HitState {
        list,
        grid,
        whole_ts,
        eff_scale,
        canvas_scene: list.crop_bounds,
        budget: &budget,
        backend: &mut backend,
        scope_cache: Vec::new(),
        unproven: Vec::new(),
        work: &mut work,
    };
    let canvas = list.crop_bounds;
    let scopes = (0..list.clip_scopes().len() as u32).map(|scope| Probe::Scope {
        scope: ClipScopeId(scope),
        canvas,
    });
    let commands = (list.commands.iter().enumerate())
        .filter(|(_, cmd)| may_have_hit_surface(cmd))
        .map(|(idx, _)| Probe::Command(idx as u32));
    for (at, part) in scopes.chain(commands).enumerate() {
        let mut planes = vec![vec![0_u8; (whole.size[0] * whole.size[1]) as usize]; 4];
        let mut keep = |pass: usize, alpha_at: &dyn Fn([u32; 2]) -> u8| {
            for (at, alpha) in planes[pass].iter_mut().enumerate() {
                let at = at as u32;
                *alpha = alpha_at([at % whole.size[0], at / whole.size[0]]);
            }
        };
        let (source, end) = match list.probe(part, &budget).unwrap() {
            ProbeOutcome::NoSurface => continue,
            ProbeOutcome::List(probe) => (Some(probe), 0),
            ProbeOutcome::BackdropMask { prefix } => (None, prefix.end as usize),
        };
        let kept = 0..whole.size[1];
        let full = source
            .as_deref()
            .map_or(ProbeSource::MaskPrefix { end, kept }, ProbeSource::List);
        state.draw(full, whole, &mut keep).unwrap();
        let samples_of = |[x, y]: [u32; 2]| -> [u8; 16] {
            std::array::from_fn(|bit| {
                let (texel, pass) = (bit as u32 / 4, bit % 4);
                let (x, y) = (x * 2 + texel % 2, y * 2 + texel / 2);
                planes[pass][(y * whole.size[0] + x) as usize]
            })
        };
        let is_partly = |pixel| samples_of(pixel).iter().any(|a| (1..255).contains(a));
        let window_at = |pixel| {
            let grid = HitGrid { pixel, ..grid };
            match &source {
                Some(probe) => {
                    let all = 0..probe.commands.len();
                    probe_window(probe, all, grid, whole_ts, eff_scale)
                }
                None => probe_window(list, 0..end, grid, whole_ts, eff_scale),
            }
        };
        let is_cut =
            |pixel| window_at(pixel).is_ok_and(|window| window != whole && window.size != [2, 2]);
        let count = grid.size[0] * grid.size[1];
        // A step without a common factor with the width goes through all columns.
        let edges = (0..count)
            .map(|nth| nth.wrapping_mul(7919) % count)
            .map(|at| [at % grid.size[0], at / grid.size[0]])
            .filter(|pixel| is_partly(*pixel) && is_cut(*pixel))
            .take(6);
        for pixel in pixels.iter().copied().chain(edges) {
            state.grid.pixel = pixel;
            let found = match &source {
                Some(probe) => state.probe_list(probe).unwrap(),
                None => state.probe_backdrop_mask(end).unwrap(),
            };
            match found {
                Ok(samples) => {
                    assert_eq!(samples, samples_of(pixel), "{label}: part {at}, {pixel:?}");
                    counts.exact += 1;
                    if is_partly(pixel) && is_cut(pixel) {
                        counts.partly_covered_in_window += 1;
                    }
                }
                Err(_) => counts.unproven += 1,
            }
        }
    }

    for &pixel in pixels {
        let grid = HitGrid { pixel, ..grid };
        let whole_halo = HitGrid {
            halo_pad: u32::MAX / 4,
            ..grid
        };
        let [found, full] = [grid, whole_halo]
            .map(|grid| hits_at(list, grid, usize::MAX, assets, &budget).unwrap());
        assert_eq!(found.hits, full.hits, "{label}: hits at {pixel:?}");
    }
}

fn test_grid(pixel: [u32; 2], size: [u32; 2], halo_pad: u32) -> HitGrid {
    HitGrid {
        pixel,
        size,
        scale: 1.0,
        rounding: FigmaRounding::Export,
        look: BlurLook::DEFAULT,
        halo_pad,
    }
}

fn compare_windowed_and_full(list: &DisplayList, size: [u32; 2], pixels: &[[u32; 2]]) {
    let assets = WorkspaceAssetStore::new();
    let mut counts = PartCounts::default();
    let grid = test_grid([0, 0], size, 32);
    check_against_full_picture(list, grid, &assets, ("list", pixels), &mut counts);
    assert!(counts.exact > 0 && counts.unproven == 0, "{counts:?}");
}

#[test]
fn windowed_samples_equal_full_samples_across_effects() {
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
    compare_windowed_and_full(&blurred_mask, [80, 80], &sample_pixels);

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
                        clip_shadow: None,
                    },
                    opacity: 1.0,
                })
                .unwrap();
            ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();
            record_named(ctx, "content");
            ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
        },
    );
    compare_windowed_and_full(&backdrop_blur_mask, [80, 80], &sample_pixels);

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
                        is_rounded_box: true,
                    },
                    opacity: 1.0,
                })
                .unwrap();
            ctx.builder.push_cmd(PaintCmd::BeginMaskContent).unwrap();
            record_named(ctx, "content");
            ctx.builder.push_cmd(PaintCmd::PopMaskGroup).unwrap();
        },
    );
    compare_windowed_and_full(&glass_mask, [80, 80], &sample_pixels);

    for align in [
        StrokeAlign::Inside,
        StrokeAlign::Outside,
        StrokeAlign::Center,
    ] {
        for weight in [6.0, 200.0] {
            let list = stroked_boolean(crop, [16.0, 16.0, 44.0, 44.0], weight, align);
            compare_windowed_and_full(&list, [80, 80], &sample_pixels);
        }
        let at_the_edge = stroked_boolean(crop, [-10.0, 0.0, 44.0, 90.0], 6.0, align);
        compare_windowed_and_full(
            &at_the_edge,
            [80, 80],
            &[[0, 0], [0, 40], [3, 79], [43, 79]],
        );
    }
}

/// A square with a hole in it that is stroked as a mask. The node has the size of the canvas.
fn stroked_boolean(
    crop: [f32; 4],
    square: [f32; 4],
    weight: f32,
    align: StrokeAlign,
) -> DisplayList {
    let mut stroked = rect_node("stroked", crop, RED);
    stroked.fills.clear();
    build_list(vec![stroked], crop, |ctx| {
        let mut leaf = |rect| BooleanExpr::Leaf {
            path: ctx.builder.push_path(PathData::rect(rect)).unwrap(),
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
        };
        let expr = BooleanExpr::Combine {
            op: BooleanOp::Subtract,
            children: vec![leaf(square), leaf([24.0, 24.0, 36.0, 36.0])],
        };
        let bool_id = ctx.builder.push_boolean(expr).unwrap();
        ctx.builder
            .push_cmd(PaintCmd::StrokeBoolean {
                bool_id,
                transform: Transform2D::identity(),
                node_size: [crop[2], crop[3]],
                weight,
                align,
                paint: ResolvedPaint::Solid(WHITE),
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            })
            .unwrap();
    })
}

#[test]
fn a_boolean_stroke_cut_at_the_canvas_is_exact_only_on_all_of_it() {
    let window = |crop: [f32; 4], square, weight, align, pixel| {
        let list = stroked_boolean(crop, square, weight, align);
        let grid = test_grid(pixel, [crop[2] as u32, crop[3] as u32], 0);
        probe_window(&list, 0..1, grid, Transform::from_scale(2.0, 2.0), 2.0)
    };
    let wide = [0.0, 0.0, 8000.0, 24.0];
    let cut = Err(UnprovenReason::DependsOnCanvasEdge);
    // The renderer has no room for 400 texels on both sides of 16,000.
    assert_eq!(
        window(wide, wide, 200.0, StrokeAlign::Inside, [4000, 12]),
        cut
    );
    assert_eq!(
        window(wide, wide, 200.0, StrokeAlign::Center, [4000, 12]),
        cut
    );
    let found = window(wide, wide, 200.0, StrokeAlign::Outside, [4000, 12]).unwrap();
    assert_eq!((found.origin, found.size), ([7598, 0], [806, 48]));
    let short = [0.0, 0.0, 400.0, 24.0];
    assert!(window(wide, short, 200.0, StrokeAlign::Inside, [100, 12]).is_ok());
    let found = window(wide, wide, 9000.0, StrokeAlign::Inside, [4000, 12]).unwrap();
    assert_eq!((found.origin, found.size), ([0, 0], [16000, 48]));
}

#[test]
fn windows_are_whole_pixels_inside_the_canvas() {
    let list = build_list(Vec::new(), [0.0, 0.0, 80.0, 80.0], |ctx| {
        let path = ctx.builder.push_path(PathData::rect([0.0; 4])).unwrap();
        ctx.builder
            .push_cmd(PaintCmd::DropShadow {
                source: EffectSource::Path {
                    path,
                    fill_rule: PathFillRule::NonZero,
                    transform: Transform2D::identity(),
                },
                color: WHITE,
                offset: [-7.3, 0.0],
                radius: 0.0,
                spread: 0.0,
                show_behind_node: true,
                blend_mode: BlendMode::Normal,
                is_layered: false,
            })
            .unwrap();
    });
    let window = |pixel, halo| {
        let grid = test_grid(pixel, [80, 80], halo);
        probe_window(&list, 0..1, grid, Transform::from_scale(2.0, 2.0), 2.0).unwrap()
    };
    // The offset along x comes on top of the halo, which knows rows only.
    let found = window([40, 40], 3);
    assert_eq!((found.origin, found.size), ([56, 72], [50, 18]));
    assert_eq!(window([0, 79], 3).origin, [0, 150]);
    assert_eq!(window([79, 0], u32::MAX).size, [160, 160]);
}
