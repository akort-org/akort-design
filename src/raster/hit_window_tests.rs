use super::{HitGrid, hits_at};
use crate::assets::WorkspaceAssetStore;
use crate::ir::{
    AkDesignDocument, BlendMode, BlurLook, ColorRgba, FigmaRounding, MaskKind, NodeId, NodeKind,
    NodeRecord, OccurrenceId, PageMeta, Paint, PaintKind, RenderBackend, ResolvedView, Transform2D,
};
use crate::limits::{DesignLimits, RequestMemoryBudget};
use crate::raster::RasterOptions;
use crate::raster::display_list::{
    BgBlurSpec, DisplayList, PaintCmd, PathData, PathFillRule, ProgressiveBlurSpec, RecordContext,
    RecordInputs, ResolvedPaint, TextureSpec, record_scene,
};
use crate::raster::frame::{FrameHead, render_frame};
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
        let (hits, _) = hits_at(&list, grid, usize::MAX, &assets, &budget).unwrap();
        let names: Vec<String> = hits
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
