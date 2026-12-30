use crate::raster::coverage::Passes;
use std::collections::HashSet;

use tiny_skia::{PathBuilder, Pixmap, Rect, Transform};

use super::super::readback::{ensure_healthy, gpu_or_skip};
use super::*;
use crate::ir::{
    BlendMode, BlurLook, BooleanOp, FigmaRounding, MaskKind, StrokeAlign, StrokeCap, StrokeJoin,
};
use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend};
use crate::raster::display_list::{
    BgBlurSpec, BooleanExpr, BooleanId, DisplayListBuilder, EffectSource, PathFillRule, PathId,
    ResolvedPaint, StrokeSpec,
};
use crate::raster::exact::unpremultiply_pixels;
use crate::raster::paint::fill_background;

pub(in crate::raster::gpu) const MIB: usize = 1024 * 1024;
pub(in crate::raster::gpu) const SIZE: [u32; 2] = [37, 21];
const COLOR: ColorRgba = ColorRgba {
    r: 0.9,
    g: 0.35,
    b: 0.1,
    a: 0.5,
};
const PAINT: ResolvedPaint = ResolvedPaint::Solid(COLOR);
const RULE: PathFillRule = PathFillRule::NonZero;
const NODE: [f32; 2] = [20.0, 10.0];

pub(in crate::raster::gpu) struct NoAssets;

impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

pub(in crate::raster::gpu) type Rendered = DesignResult<(Vec<u8>, Vec<CapabilityDiagnostic>)>;

pub(in crate::raster) struct Rig {
    pub ctx: GpuContext,
    pipes: GpuPipelines,
    pool: TexturePool,
    images: GpuImageCache,
    pub budget: RequestMemoryBudget,
}

impl Rig {
    pub(in crate::raster) fn new(test: &str) -> Option<Self> {
        let ctx = gpu_or_skip(test)?;
        Some(Self {
            pipes: GpuPipelines::new(&ctx.device),
            pool: TexturePool::new(&ctx),
            images: GpuImageCache::new(&ctx),
            budget: RequestMemoryBudget::new(8 * MIB),
            ctx,
        })
    }

    /// How many slices a 2x frame is drawn in at first.
    pub(in crate::raster) fn slices_of(&self, dl: &DisplayList, target: &GpuReplayTarget) -> usize {
        let (longest, cap) = (
            self.ctx.limits.max_texture_dimension_2d,
            self.ctx.vram_budget().limit_bytes(),
        );
        let planner = SlicePlanner::new(dl, target, &self.budget, longest, cap);
        match planner.forced(self.ctx.forced_slices).first().unwrap() {
            SupersamplePlan::Active(plan) => plan.slices.len(),
            other => panic!("not at 2x: {other:?}"),
        }
    }

    /// Stands in for an adapter whose textures end at `max` pixels.
    pub(in crate::raster::gpu) fn limit_texture_edge(&mut self, max: u32) {
        self.ctx.limits.max_texture_dimension_2d = max;
        self.pool = TexturePool::new(&self.ctx);
    }

    pub(in crate::raster::gpu) fn forget_images(&mut self) {
        self.images = GpuImageCache::new(&self.ctx);
    }

    /// Leaves a pipeline that most frames draw with invalid.
    pub(in crate::raster::gpu) fn break_pipelines(&mut self) {
        use crate::raster::gpu::pipelines::{COLOR_FORMAT, LazyShader, Program, Target};
        let device = &self.ctx.device;
        let shader = LazyShader::new(device, "broken.wgsl", "fn vs_fullscreen( {");
        let layout = device.create_pipeline_layout(&Default::default());
        self.pipes.stencil_nonzero_4x = Program::fullscreen(&shader, &layout, "vs_fullscreen")
            .pipeline("broken", "fs_broken", Target::msaa(COLOR_FORMAT));
    }

    pub(in crate::raster) fn resources(&mut self) -> GpuReplayResources<'_> {
        GpuReplayResources {
            ctx: &self.ctx,
            pipes: &mut self.pipes,
            pool: &mut self.pool,
            images: &mut self.images,
            assets: &NoAssets,
            budget: &self.budget,
        }
    }

    pub(in crate::raster::gpu) fn render(
        &mut self,
        dl: &DisplayList,
        background: Option<ColorRgba>,
    ) -> Rendered {
        let resources = self.resources();
        let target = GpuReplayTarget {
            viewport_ts: Transform2D::identity(),
            eff_scale: 1.0,
            target_size: SIZE,
            background,
            rounding: FigmaRounding::DEFAULT,
            look: BlurLook::DEFAULT,
        };
        let mut found = Vec::new();
        let (pixels, _res) =
            render_display_list_to_rgba_blocking(resources, dl, target, &mut found)?;
        Ok((pixels, found))
    }
}

pub(in crate::raster::gpu) fn cpu_render(
    dl: &DisplayList,
    background: Option<ColorRgba>,
) -> DesignResult<Vec<u8>> {
    let mut target = Pixmap::new(SIZE[0], SIZE[1]).unwrap();
    fill_background(&mut target, background);
    let params = CpuReplayParams {
        viewport_ts: Transform::identity(),
        eff_scale: 1.0,
        passes: Passes::Mean,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let budget = RequestMemoryBudget::new(8 * MIB);
    CpuTinySkiaBackend::new(&NoAssets, budget).replay_into_pixmap(
        dl,
        &mut target,
        params,
        &mut Vec::new(),
    )?;
    let mut pixels = target.take();
    unpremultiply_pixels(&mut pixels, FigmaRounding::DEFAULT);
    Ok(pixels)
}

pub(in crate::raster::gpu) fn list(build: impl FnOnce(&mut DisplayListBuilder)) -> DisplayList {
    let budget = RequestMemoryBudget::new(MIB);
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget).unwrap();
    build(&mut builder);
    builder.finish()
}

/// `PathId(0)` is a small rectangle and nothing else is defined.
pub(in crate::raster::gpu) fn list_of(commands: Vec<PaintCmd>) -> DisplayList {
    list(|b| {
        let rect = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 4.0, 4.0).unwrap());
        b.push_tiny_skia_path(&rect).unwrap();
        for cmd in commands {
            b.push_cmd(cmd).unwrap();
        }
    })
}

pub(in crate::raster::gpu) fn fill(path: PathId) -> PaintCmd {
    PaintCmd::FillPath {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        node_size: NODE,
        paint: PAINT,
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    }
}

pub(in crate::raster::gpu) fn clip(path: PathId) -> PaintCmd {
    PaintCmd::PushClip {
        path,
        fill_rule: RULE,
        transform: Transform2D::identity(),
        inverted: false,
    }
}

fn isolated(bg_blurs: Vec<BgBlurSpec>) -> PaintCmd {
    PaintCmd::PushIsolatedLayer {
        opacity: 0.5,
        blend_mode: BlendMode::Multiply,
        layer_blur_radius: Some(2.0),
        bg_blurs,
        bounds_hint: None,
    }
}

fn pass_through() -> PaintCmd {
    PaintCmd::PushPassThroughLayer {
        opacity: 0.5,
        roi_scene_bounds: None,
    }
}

fn mask(kind: MaskKind, path: Option<PathId>) -> PaintCmd {
    PaintCmd::PushMaskGroup {
        kind,
        vector_mask: path.map(|path| (path, RULE, Transform2D::identity())),
    }
}

pub(in crate::raster::gpu) fn every_variant() -> DisplayList {
    let identity = Transform2D::identity();
    list(|b| {
        let rect = PathBuilder::from_rect(Rect::from_xywh(3.0, 2.0, 20.0, 10.0).unwrap());
        let path = b.push_tiny_skia_path(&rect).unwrap();
        let leaf = BooleanExpr::Leaf {
            path,
            fill_rule: RULE,
            transform: identity,
        };
        let expr = BooleanExpr::Combine {
            op: BooleanOp::Union,
            children: vec![leaf.clone(), leaf],
        };
        let bool_id = b.push_boolean(expr).unwrap();
        let blur = BgBlurSpec {
            path,
            fill_rule: RULE,
            transform: identity,
            radius: 3.0,
            is_rect: true,
            is_in_round_clip: false,
            clip_shadow: None,
            cut: None,
            ink: None,
        };
        let begin = b.begin_subtree(Some([500.0, 500.0, 501.0, 501.0])).unwrap();
        for cmd in [
            fill(path),
            PaintCmd::StrokePath {
                path,
                fill_rule: RULE,
                transform: identity,
                node_size: NODE,
                stroke: StrokeSpec {
                    weight: 2.0,
                    align: StrokeAlign::Inside,
                    cap: StrokeCap::None,
                    join: StrokeJoin::Miter,
                    miter_limit: 4.0,
                    dash_pattern: Vec::new(),
                    dash_offset: 0.0,
                    ring: None,
                    open_shape: false,
                    svg_hairline_compat: false,
                },
                paint: PAINT,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            },
            clip(path),
            isolated(vec![blur]),
            fill(path),
            PaintCmd::PopIsolatedLayer,
            pass_through(),
            fill(path),
            PaintCmd::PopPassThroughLayer,
            PaintCmd::PopClip,
            mask(MaskKind::Vector, Some(path)),
            PaintCmd::BeginMaskContent,
            fill(path),
            PaintCmd::PopMaskGroup,
            mask(MaskKind::Luminance, None),
            fill(path),
            PaintCmd::BeginMaskContent,
            fill(path),
            PaintCmd::PopMaskGroup,
            PaintCmd::BackgroundBlur {
                spec: blur,
                opacity: 1.0,
            },
            PaintCmd::DropShadow {
                source: EffectSource::Path {
                    path,
                    fill_rule: RULE,
                    transform: identity,
                },
                color: COLOR,
                offset: [1.0, 2.0],
                radius: 3.0,
                spread: 1.0,
                show_behind_node: false,
                blend_mode: BlendMode::Normal,
                is_layered: false,
            },
            PaintCmd::InnerShadow {
                source: EffectSource::Boolean(bool_id),
                color: COLOR,
                offset: [1.0, 2.0],
                radius: 3.0,
                spread: 0.0,
                blend_mode: BlendMode::Normal,
            },
            PaintCmd::FillBoolean {
                bool_id,
                transform: identity,
                node_size: NODE,
                paint: PAINT,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            },
            PaintCmd::StrokeBoolean {
                bool_id,
                transform: identity,
                node_size: NODE,
                weight: 1.0,
                align: StrokeAlign::Outside,
                paint: PAINT,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            },
            PaintCmd::DrawSvgIcon {
                tinted_svg: concat!(
                    r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4">"#,
                    r##"<rect width="4" height="4" fill="#123456"/></svg>"##
                )
                .to_owned(),
                transform: identity,
                svg_size: [4.0, 4.0],
                node_size: [8.0, 8.0],
            },
        ] {
            b.push_cmd(cmd).unwrap();
        }
        b.end_subtree(begin).unwrap();
    })
}

#[test]
fn replay_accepts_every_command_variant() {
    let dl = every_variant();
    let kinds: HashSet<_> = dl.commands.iter().map(std::mem::discriminant).collect();
    assert_eq!(kinds.len(), 19, "every PaintCmd but DrawInlineImage");
    cpu_render(&dl, None).unwrap();
    let Some(mut rig) = Rig::new("replay_accepts_every_command_variant") else {
        return;
    };
    let (pixels, _) = rig.render(&dl, None).unwrap();
    assert_eq!(pixels.len(), 37 * 21 * 4);
    ensure_healthy(&rig.ctx).unwrap();
}

#[test]
fn replay_background_matches_cpu_bytes_and_keeps_recorded_diagnostics_once() {
    let recorded = CapabilityDiagnostic {
        code: "Recorded".to_owned(),
        node_id: None,
        message: "from the recorder".to_owned(),
    };
    let mut dl = list(|b| b.push_diagnostic_dedup(recorded.clone()).unwrap());
    // Must be ignored in favour of the target background, as on the CPU.
    dl.background = Some(ColorRgba::new(0.0, 1.0, 0.0, 1.0));
    let Some(mut rig) = Rig::new("replay_background_matches_cpu_bytes") else {
        return;
    };
    // The straight bytes come from the Python reference.
    for (background, expected) in [
        (None, [0; 4]),
        (
            Some(ColorRgba::new(0.2, 0.7, 1.0, 1.0)),
            [51, 178, 255, 255],
        ),
        (Some(COLOR), [231, 90, 26, 127]),
        (
            Some(ColorRgba::new(1.0, 0.613, 0.07, 0.013)),
            [255, 170, 0, 3],
        ),
        (
            Some(ColorRgba::new(3.0, -1.0, 0.501, 0.998)),
            [255, 0, 127, 254],
        ),
    ] {
        let (pixels, found) = rig.render(&dl, background).unwrap();
        assert_eq!(pixels, expected.repeat(37 * 21));
        assert_eq!(pixels, cpu_render(&dl, background).unwrap());
        assert_eq!(found, std::slice::from_ref(&recorded));
        assert_eq!(rig.budget.current_bytes(), 0);
    }
}

#[test]
fn replay_rejects_the_malformed_lists_the_cpu_rejects() {
    let subtree = |end_index| PaintCmd::BeginSubtree {
        cull_bounds: None,
        end_index,
    };
    let (rect, missing) = (PathId(0), PathId(9));
    let lists = [
        vec![subtree(0)],
        vec![subtree(2), subtree(2), PaintCmd::EndSubtree],
        vec![PaintCmd::EndSubtree],
        vec![PaintCmd::PopClip],
        vec![clip(rect)],
        vec![PaintCmd::PopIsolatedLayer],
        vec![PaintCmd::PopPassThroughLayer],
        vec![isolated(Vec::new())],
        vec![pass_through()],
        vec![isolated(Vec::new()), PaintCmd::PopPassThroughLayer],
        vec![
            isolated(Vec::new()),
            clip(rect),
            PaintCmd::PopIsolatedLayer,
            PaintCmd::PopClip,
        ],
        vec![
            clip(rect),
            isolated(Vec::new()),
            PaintCmd::PopClip,
            PaintCmd::PopIsolatedLayer,
        ],
        vec![PaintCmd::BeginMaskContent],
        vec![mask(MaskKind::Alpha, None), PaintCmd::PopMaskGroup],
        vec![mask(MaskKind::Vector, Some(rect)), PaintCmd::PopMaskGroup],
        vec![
            mask(MaskKind::Alpha, None),
            PaintCmd::BeginMaskContent,
            PaintCmd::BeginMaskContent,
        ],
        vec![mask(MaskKind::Alpha, Some(rect))],
        vec![fill(missing)],
        vec![clip(missing)],
        vec![PaintCmd::InnerShadow {
            source: EffectSource::Boolean(BooleanId(0)),
            color: COLOR,
            offset: [0.0; 2],
            radius: 1.0,
            spread: 0.0,
            blend_mode: BlendMode::Normal,
        }],
    ];
    let mut rig = Rig::new("replay_rejects_the_malformed_lists");
    for commands in lists {
        let dl = &list_of(commands);
        let cpu = cpu_render(dl, None);
        assert!(
            matches!(cpu, Err(DesignError::Internal(_))),
            "CPU accepted {:?}",
            dl.commands
        );
        if let Some(rig) = &mut rig {
            let gpu = rig.render(dl, None);
            assert!(
                matches!(gpu, Err(DesignError::Internal(_))),
                "GPU accepted {:?}",
                dl.commands
            );
        }
    }
    if let Some(rig) = &rig {
        ensure_healthy(&rig.ctx).unwrap();
    }
}

#[test]
fn replay_skips_past_the_pop_that_matches_the_layer() {
    let dl = list_of(vec![
        isolated(Vec::new()),
        pass_through(),
        isolated(Vec::new()),
        PaintCmd::PopIsolatedLayer,
        PaintCmd::PopPassThroughLayer,
        PaintCmd::PopIsolatedLayer,
        pass_through(),
        mask(MaskKind::Alpha, None),
        mask(MaskKind::Alpha, None),
        PaintCmd::BeginMaskContent,
        PaintCmd::PopMaskGroup,
        PaintCmd::BeginMaskContent,
        PaintCmd::PopMaskGroup,
    ]);
    for (push, next) in [(0, 6), (1, 5), (2, 4), (7, 13), (8, 11)] {
        assert_eq!(index_after_layer(&dl, push).unwrap(), next);
    }
    assert!(matches!(
        index_after_layer(&dl, 6),
        Err(DesignError::Internal(_))
    ));
}
