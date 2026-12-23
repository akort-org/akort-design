//! 2x supersampling of a whole replay: when it runs, and the pass that averages it back down.

use super::EXACT_BLUR_SIGMA;
use super::device::{PoolTextureFormat, PooledTexture, TextureKey};
use super::pack::{COMPOSITE_MODE_PRESENT, CompositeUniform};
use super::pipelines::MSAA_SAMPLES;
use super::replay_state::{GpuReplaySession, UploadKind};
use crate::error::DesignResult;
use crate::ir::{BlendMode, CapabilityDiagnostic};
use crate::raster::display_list::{DisplayList, PaintCmd};
use crate::raster::effects::clamp_effect_sigma;

/// Whether to render at twice the target size and average the result down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SupersamplePlan {
    /// The scale gets no supersampling on the CPU either, so 1x is not a degradation.
    Inactive,
    Active,
    Refused {
        limit: &'static str,
        actual: u64,
        max: u64,
    },
}

/// Ignores current VRAM usage, because the idle pool and the image cache are reclaimable.
pub(super) fn plan_supersample(
    eff_scale: f32,
    [width, height]: [u32; 2],
    max_dimension: u32,
    vram_cap: u64,
) -> SupersamplePlan {
    if !eff_scale.is_finite() || eff_scale <= 0.0 || eff_scale > 2.0 {
        return SupersamplePlan::Inactive;
    }
    let (side, max) = (u64::from(width.max(height)) * 2, u64::from(max_dimension));
    if side > max {
        return SupersamplePlan::Refused {
            limit: "MAX_GPU_TEXTURE_DIMENSION",
            actual: side,
            max,
        };
    }
    let bytes = |[width, height]: [u32; 2], format, sample_count| {
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let key = TextureKey {
            width,
            height,
            format,
            sample_count,
            usage,
        };
        key.byte_size().unwrap_or(u64::MAX)
    };
    // Cannot overflow, because the doubled sides fit the device limit.
    let (ss_size, rgba) = ([width * 2, height * 2], PoolTextureFormat::Rgba8Unorm);
    let actual = bytes(ss_size, rgba, MSAA_SAMPLES)
        .saturating_add(bytes(ss_size, rgba, 1))
        .saturating_add(bytes(
            ss_size,
            PoolTextureFormat::Depth24PlusStencil8,
            MSAA_SAMPLES,
        ))
        .saturating_add(bytes([width, height], rgba, 1));
    if actual > vram_cap {
        return SupersamplePlan::Refused {
            limit: "MAX_GPU_VRAM_BYTES",
            actual,
            max: vram_cap,
        };
    }
    SupersamplePlan::Active
}

/// How one replay renders the frame, in the order in which attempts step down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReplayAttempt {
    /// 2x, with blurs approximated only where the work cap leaves no room for them.
    DoubleExact,
    /// 2x, with every large blur approximated by a pyramid.
    DoublePyramid,
    /// 1x, with blurs as in `DoubleExact`.
    Single,
}

impl ReplayAttempt {
    pub(super) fn factor(self) -> u32 {
        match self {
            Self::DoubleExact | Self::DoublePyramid => 2,
            Self::Single => 1,
        }
    }

    /// The attempt that follows one that exceeded `limit`; pyramids save only texel operations.
    pub(super) fn after_limit(self, limit: &str, dl: &DisplayList, eff_scale: f32) -> Self {
        let helps = self == Self::DoubleExact
            && limit == "MAX_GPU_TEXEL_OPS"
            && has_large_blur(dl, eff_scale * self.factor() as f32);
        if helps {
            Self::DoublePyramid
        } else {
            Self::Single
        }
    }
}

/// Whether some blur of `dl` can take the pyramid; pass-through layers blur a delta, which cannot.
fn has_large_blur(dl: &DisplayList, eff_scale: f32) -> bool {
    let large = |radius| clamp_effect_sigma(radius, eff_scale) > EXACT_BLUR_SIGMA;
    dl.commands.iter().any(|cmd| match cmd {
        PaintCmd::PushIsolatedLayer {
            layer_blur_radius,
            bg_blurs,
            ..
        } => layer_blur_radius.is_some_and(large) || bg_blurs.iter().any(|spec| large(spec.radius)),
        PaintCmd::BackgroundBlur { spec, .. } => large(spec.radius),
        PaintCmd::DropShadow { radius, .. } | PaintCmd::InnerShadow { radius, .. } => {
            large(*radius)
        }
        _ => false,
    })
}

/// Reports that a 2x frame exceeded `limit` and that `next` replaces it.
pub(super) fn step_down_diagnostic(
    next: ReplayAttempt,
    limit: &str,
    actual: u64,
    max: u64,
) -> CapabilityDiagnostic {
    let (code, action) = match next {
        ReplayAttempt::Single => ("GpuSupersampleFallback", "falling back to 1x rendering"),
        ReplayAttempt::DoubleExact | ReplayAttempt::DoublePyramid => (
            "GpuSupersamplePyramidRetry",
            "retrying at 2x with large blurs approximated by pyramids",
        ),
    };
    CapabilityDiagnostic {
        code: code.to_owned(),
        node_id: None,
        message: format!("2x supersampling exceeded {limit} ({actual} > {max}); {action}"),
    }
}

/// Reports that the adapter had less memory than the VRAM budget allows, so that 1x replaces the 2x frame.
pub(super) fn out_of_memory_diagnostic(reason: &str) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "GpuSupersampleFallback".to_owned(),
        node_id: None,
        message: format!("2x supersampling failed ({reason}); falling back to 1x rendering"),
    }
}

/// Averages 2x2 pixels of `source` into a `size` texture with the CPU's byte rounding.
pub(super) fn downsample_2x(
    session: &mut GpuReplaySession<'_>,
    source: &PooledTexture,
    size: [u32; 2],
) -> DesignResult<PooledTexture> {
    let [width, height] = size;
    session.charge_post_pass(width, height, 4)?;
    let output = session.acquire_texture(TextureKey {
        width,
        height,
        ..source.key()
    })?;
    let dst_size = size.map(|side| side as f32);
    let uniform = CompositeUniform {
        color: [0.0; 4],
        opacity: 1.0,
        offset: [0.0; 2],
        src_size: dst_size.map(|side| side * 2.0),
        dst_size,
        mode: COMPOSITE_MODE_PRESENT,
        blend_mode: BlendMode::Normal,
        flags: 0,
    };
    let kind = UploadKind::Uniform;
    let align = session.default_alignment(kind);
    let params = session.upload_records(kind, align, CompositeUniform::SIZE, |writer| {
        uniform.write(writer)
    })?;

    let pipes = session.pipes;
    let view = |target: &PooledTexture| target.texture().create_view(&Default::default());
    let (source_view, output_view) = (view(source), view(&output));
    let bind = |layout, resources: &[wgpu::BindingResource<'_>]| {
        let entries: Vec<_> = (0..)
            .zip(resources)
            .map(|(binding, resource)| wgpu::BindGroupEntry {
                binding,
                resource: resource.clone(),
            })
            .collect();
        let device = &session.ctx.device;
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("downsample-2x"),
            layout,
            entries: &entries,
        })
    };
    let params = bind(&pipes.layouts.composite_bg0_bgl, &[params.binding()]);
    let inputs = bind(
        &pipes.layouts.composite_bg1_bgl,
        &[
            wgpu::BindingResource::TextureView(&source_view),
            wgpu::BindingResource::TextureView(&pipes.dummies.dummy_rgba_1x),
            wgpu::BindingResource::TextureView(&pipes.dummies.dummy_msaa_4x_rgba),
            wgpu::BindingResource::Sampler(&pipes.linear_clamp_sampler),
        ],
    );
    let encoder = &mut session.encoder;
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("downsample-2x"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &output_view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
    pass.set_pipeline(&pipes.downsample_2x_1x);
    pass.set_bind_group(0, &params, &[]);
    pass.set_bind_group(1, &inputs, &[]);
    pass.draw(0..3, 0..1);
    drop(pass);
    Ok(output)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use tiny_skia::{PathBuilder, Pixmap, Rect, Transform};

    use super::super::WASM_VRAM_BUDGET_BYTES;
    use super::super::device::VramReservation;
    use super::super::readback::{ensure_healthy, readback_texture_rgba_blocking};
    use super::super::replay::tests::{
        MIB, NoAssets, Rig, SIZE, clip, every_variant, fill, list, list_of,
    };
    use super::super::replay::{
        GpuReplayTarget, render_display_list_to_rgba_blocking, render_display_list_to_texture,
    };
    use super::*;
    use crate::error::DesignError;
    use crate::ir::{BooleanOp, ColorRgba, MaskKind, StrokeAlign, Transform2D};
    use crate::limits::RequestMemoryBudget;
    use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend};
    use crate::raster::display_list::{
        BgBlurSpec, BooleanExpr, EffectSource, InlineImage, PathFillRule, PathId, ResolvedPaint,
    };
    use crate::raster::supersample::downsample_2x_band_into_canvas;

    /// The first scale above the supersampled range.
    const PLAIN_SCALE: f32 = f32::from_bits(2.0_f32.to_bits() + 1);

    fn target(ts: [f32; 3], eff_scale: f32, target_size: [u32; 2]) -> GpuReplayTarget {
        let [scale, x, y] = ts;
        let mut viewport_ts = Transform2D::identity();
        (viewport_ts.m00, viewport_ts.m11) = (scale, scale);
        (viewport_ts.m02, viewport_ts.m12) = (x, y);
        GpuReplayTarget {
            viewport_ts,
            eff_scale,
            target_size,
            background: None,
        }
    }

    /// Reserves the VRAM budget down to `left` bytes, so that a small frame can come near its end.
    fn leave_vram(rig: &Rig, left: u64) -> VramReservation {
        let vram = rig.ctx.vram_budget();
        vram.try_reserve(vram.limit_bytes() - left).unwrap()
    }

    /// Premultiplied pixels of one render.
    fn render(
        rig: &mut Rig,
        dl: &DisplayList,
        target: GpuReplayTarget,
        found: &mut Vec<CapabilityDiagnostic>,
    ) -> Vec<u8> {
        let texture = render_display_list_to_texture(rig.resources(), dl, target, found).unwrap();
        let ([width, height], vram) = (target.target_size, rig.ctx.vram_budget());
        assert_eq!(texture.texture().width(), width);
        assert_eq!(texture.texture().height(), height);
        let (ctx, budget, texture) = (&rig.ctx, &rig.budget, texture.texture());
        let read = readback_texture_rgba_blocking(ctx, vram, budget, texture, width, height, false);
        ensure_healthy(ctx).unwrap();
        read.unwrap().0
    }

    fn diagnostic(code: &str) -> CapabilityDiagnostic {
        CapabilityDiagnostic {
            code: code.to_owned(),
            node_id: None,
            message: code.to_lowercase(),
        }
    }

    #[test]
    fn only_scales_in_the_cpu_range_are_supersampled() {
        let plan = |scale| plan_supersample(scale, [64, 32], 8192, u64::MAX);
        for scale in [f32::MIN_POSITIVE, 0.5, 1.0, 2.0] {
            assert_eq!(plan(scale), SupersamplePlan::Active, "{scale}");
        }
        let infinite = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
        for scale in [0.0, -0.0, -1.0, PLAIN_SCALE].into_iter().chain(infinite) {
            assert_eq!(plan(scale), SupersamplePlan::Inactive, "{scale}");
        }
    }

    #[test]
    fn the_plan_refuses_what_exceeds_the_device_or_the_vram_cap() {
        let plan = |size, cap| plan_supersample(1.0, size, 8192, cap);
        for size in [[4096, 1], [1, 4096]] {
            assert_eq!(plan(size, u64::MAX), SupersamplePlan::Active);
        }
        for (size, actual) in [
            ([4097, 1], 8194),
            ([1, 4097], 8194),
            ([u32::MAX, 1], u64::from(u32::MAX) * 2),
        ] {
            let refused = SupersamplePlan::Refused {
                limit: "MAX_GPU_TEXTURE_DIMENSION",
                actual,
                max: 8192,
            };
            assert_eq!(plan(size, u64::MAX), refused);
        }
        let odd = plan_supersample(1.0, [4096, 1], 8191, u64::MAX);
        assert!(matches!(odd, SupersamplePlan::Refused { max: 8191, .. }));

        // Per target pixel: 4 texels of 4x RGBA8, 1x RGBA8 and 4x depth-stencil, then the output.
        let bytes = 100 * 50 * (4 * (4 * 4 + 4 + 4 * 8) + 4);
        assert_eq!(plan([100, 50], bytes), SupersamplePlan::Active);
        let refused = SupersamplePlan::Refused {
            limit: "MAX_GPU_VRAM_BYTES",
            actual: bytes,
            max: bytes - 1,
        };
        assert_eq!(plan([100, 50], bytes - 1), refused);
    }

    #[test]
    fn attempts_step_down_from_2x_exact_over_2x_pyramid_to_1x() {
        use ReplayAttempt::{DoubleExact, DoublePyramid, Single};

        const TEXELS: &str = "MAX_GPU_TEXEL_OPS";
        let background_blur = |radius| {
            list_of(vec![PaintCmd::BackgroundBlur {
                spec: BgBlurSpec {
                    path: PathId(0),
                    fill_rule: PathFillRule::NonZero,
                    transform: Transform2D::identity(),
                    radius,
                },
                opacity: 1.0,
            }])
        };
        // At scale 1 the radius is the sigma of the 2x frame.
        let (large, small) = (background_blur(24.5), background_blur(24.0));
        assert_eq!(DoubleExact.after_limit(TEXELS, &large, 1.0), DoublePyramid);
        assert_eq!(DoublePyramid.after_limit(TEXELS, &large, 1.0), Single);
        assert_eq!(DoubleExact.after_limit(TEXELS, &small, 1.0), Single);
        assert_eq!(DoubleExact.after_limit(TEXELS, &small, 1.5), DoublePyramid);
        for limit in ["MAX_GPU_VRAM_BYTES", "MAX_GPU_DRAW_CALLS"] {
            assert_eq!(DoubleExact.after_limit(limit, &large, 1.0), Single);
        }
        let factors = [DoubleExact, DoublePyramid, Single].map(ReplayAttempt::factor);
        assert_eq!(factors, [2, 2, 1]);
        for (next, code) in [
            (DoublePyramid, "GpuSupersamplePyramidRetry"),
            (Single, "GpuSupersampleFallback"),
        ] {
            let found = step_down_diagnostic(next, TEXELS, 3, 2);
            assert_eq!(found.code, code);
            assert!(found.message.contains("MAX_GPU_TEXEL_OPS (3 > 2)"));
        }
    }

    #[test]
    fn supersampling_is_the_byte_average_of_a_double_size_render() {
        let Some(mut rig) = Rig::new("supersampling_is_the_byte_average") else {
            return;
        };
        let (dl, [width, height]) = (every_variant(), SIZE);
        let [scale, x, y] = [1.37, 0.3, 0.7];
        let mut found = Vec::new();
        let actual = render(&mut rig, &dl, target([scale, x, y], 2.0, SIZE), &mut found);

        // At an effective scale of 4 nothing is supersampled, so this is the raw 2x pass.
        let double = target([scale * 2.0, x * 2.0, y * 2.0], 4.0, SIZE.map(|v| v * 2));
        let double = render(&mut rig, &dl, double, &mut found);
        let row = 2 * width as usize;
        let mut expected = Vec::new();
        for (py, px) in (0..height as usize).flat_map(|y| (0..width as usize).map(move |x| (y, x)))
        {
            let channel = |c: usize| {
                let at = |dx, dy| u16::from(double[4 * ((2 * py + dy) * row + 2 * px + dx) + c]);
                ((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) >> 2) as u8
            };
            let alpha = channel(3);
            expected.extend([0, 1, 2].map(|c| channel(c).min(alpha)));
            expected.push(alpha);
        }
        assert_eq!(actual, expected);
        let plain = target([scale, x, y], PLAIN_SCALE, SIZE);
        assert_ne!(actual, render(&mut rig, &dl, plain, &mut found));
        assert!(found.is_empty(), "{found:?}");
    }

    /// Premultiplied pixels of a plain CPU replay at `scale` times [`SIZE`].
    fn cpu_replay(dl: &DisplayList, scale: u16) -> Pixmap {
        let [width, height] = SIZE.map(|side| side * u32::from(scale));
        let mut pixmap = Pixmap::new(width, height).unwrap();
        let eff_scale = f32::from(scale);
        let params = CpuReplayParams {
            viewport_ts: Transform::from_scale(eff_scale, eff_scale),
            eff_scale,
            band_cull_active: false,
            band_cull_pad_px: 0.0,
        };
        CpuTinySkiaBackend::new(&NoAssets, RequestMemoryBudget::new(8 * MIB))
            .replay_into_pixmap(dl, &mut pixmap, params, &mut Vec::new())
            .unwrap();
        pixmap
    }

    #[test]
    fn boolean_strokes_match_the_supersampled_cpu_replay() {
        let Some(mut rig) = Rig::new("boolean_strokes_match_the_supersampled_cpu") else {
            return;
        };
        let max_diff = |a: &[u8], b: &[u8]| {
            let diffs = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b));
            diffs.max().unwrap()
        };
        // Pixels to grow by round at the replay scale, so a centered odd weight differs from 1x.
        for (align, same_as_1x) in [
            (StrokeAlign::Inside, true),
            (StrokeAlign::Center, false),
            (StrokeAlign::Outside, true),
        ] {
            let dl = list(|b| {
                let children =
                    [[0.0, 4.0, 24.0, 12.0], [10.0, 8.0, 20.0, 5.0]].map(|[x, y, w, h]| {
                        let rect = Rect::from_xywh(x, y, w, h).unwrap();
                        let path = b.push_tiny_skia_path(&PathBuilder::from_rect(rect));
                        BooleanExpr::Leaf {
                            path: path.unwrap(),
                            fill_rule: PathFillRule::NonZero,
                            transform: Transform2D::identity(),
                        }
                    });
                let expr = BooleanExpr::Combine {
                    op: BooleanOp::Subtract,
                    children: children.to_vec(),
                };
                let bool_id = b.push_boolean(expr).unwrap();
                b.push_cmd(PaintCmd::StrokeBoolean {
                    bool_id,
                    transform: Transform2D::identity(),
                    node_size: [24.0, 12.0],
                    weight: 3.0,
                    align,
                    paint: ResolvedPaint::Solid(ColorRgba::new(0.9, 0.35, 0.1, 0.5)),
                    blend_mode: BlendMode::Normal,
                    opacity: 1.0,
                })
                .unwrap();
            });
            let mut expected = Pixmap::new(SIZE[0], SIZE[1]).unwrap();
            downsample_2x_band_into_canvas(&cpu_replay(&dl, 2), &mut expected, 0, 0, SIZE[1]);
            let view = target([1.0, 0.0, 0.0], 1.0, SIZE);
            let actual = render(&mut rig, &dl, view, &mut Vec::new());
            let diff = max_diff(&actual, expected.data());
            assert!(diff <= 1, "{align:?}: off by {diff}");
            let from_1x = max_diff(cpu_replay(&dl, 1).data(), expected.data());
            assert_eq!(from_1x <= 3, same_as_1x, "{align:?}: 1x off by {from_1x}");
        }
    }

    #[test]
    fn a_target_wider_than_half_the_device_limit_steps_down_once() {
        let Some(mut rig) = Rig::new("a_target_wider_than_half_the_device_limit") else {
            return;
        };
        let (caller, recorded) = (diagnostic("Caller"), diagnostic("Recorded"));
        let mut dl = list_of(vec![fill(PathId(0))]);
        dl.diagnostics.push(recorded.clone());
        let max = rig.ctx.limits.max_texture_dimension_2d;
        let (ts, size) = ([1.0, 0.3, 0.6], [max / 2 + 1, 5]);
        let mut found = vec![caller.clone()];
        let actual = render(&mut rig, &dl, target(ts, 1.0, size), &mut found);

        let plain = target(ts, PLAIN_SCALE, size);
        assert_eq!(actual, render(&mut rig, &dl, plain, &mut Vec::new()));
        assert_eq!(&found[..2], [caller, recorded]);
        assert_eq!(found.len(), 3, "{found:?}");
        assert_eq!(found[2].code, "GpuSupersampleFallback");
        let numbers = format!("MAX_GPU_TEXTURE_DIMENSION ({} > {max})", 2 * (max / 2 + 1));
        assert!(found[2].message.contains(&numbers), "{found:?}");
    }

    #[test]
    fn a_frame_or_image_over_the_limit_of_a_small_device_is_an_error() {
        let Some(mut rig) = Rig::new("a_frame_or_image_over_the_limit_of_a_small_device") else {
            return;
        };
        rig.limit_texture_edge(64);
        let texels = InlineImage::new(65, 1, vec![255; 65 * 4]).unwrap();
        let image = PaintCmd::DrawInlineImage {
            image: texels,
            transform: Transform2D::identity(),
            node_size: [8.0, 8.0],
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        };
        for (cmd, size) in [(fill(PathId(0)), [65, 5]), (image, [16, 16])] {
            let view = target([1.0, 0.0, 0.0], PLAIN_SCALE, size);
            let (dl, mut found) = (list_of(vec![cmd]), Vec::new());
            let rendered = render_display_list_to_texture(rig.resources(), &dl, view, &mut found);
            let Err(DesignError::LimitExceeded { limit, actual, max }) = rendered else {
                panic!("{size:?} did not hit a limit");
            };
            assert_eq!((limit, actual, max), ("MAX_GPU_TEXTURE_DIMENSION", 65, 64));
        }
    }

    #[test]
    fn idle_textures_of_a_frame_near_the_vram_cap_do_not_block_its_readback() {
        let Some(mut rig) = Rig::new("idle_textures_of_a_frame_near_the_vram_cap") else {
            return;
        };
        rig.budget = RequestMemoryBudget::new(64 * MIB);
        let _pin = leave_vram(&rig, 1024 * MIB as u64);
        // The 2x frame takes 1060 of 1073 MB, and the staging buffer needs 20 MB more.
        let view = target([1.0, 0.0, 0.0], 1.0, [2000, 2500]);
        let (dl, mut found) = (list_of(vec![fill(PathId(0))]), Vec::new());
        let rendered = render_display_list_to_rgba_blocking(rig.resources(), &dl, view, &mut found);
        assert_eq!(rendered.unwrap().0.len(), 2000 * 2500 * 4);
        assert!(found.is_empty(), "{found:?}");
    }

    /// `count` rectangles of `[x, y, w, h]`, each multiplied with what lies below.
    fn multiplied(count: usize, [x, y, w, h]: [f32; 4]) -> DisplayList {
        list(|b| {
            let rect = PathBuilder::from_rect(Rect::from_xywh(x, y, w, h).unwrap());
            let path = b.push_tiny_skia_path(&rect).unwrap();
            for _ in 0..count {
                let mut cmd = fill(path);
                if let PaintCmd::FillPath { blend_mode, .. } = &mut cmd {
                    *blend_mode = BlendMode::Multiply;
                }
                b.push_cmd(cmd).unwrap();
            }
        })
    }

    #[test]
    fn work_and_memory_of_a_double_size_frame_follow_what_is_visible() {
        const SCREEN: [u32; 2] = [1974, 1525];
        let Some(mut rig) = Rig::new("work_and_memory_of_a_double_size_frame") else {
            return;
        };
        rig.budget = RequestMemoryBudget::new(64 * MIB);
        // At 2x the whole screen has 48 M samples, so 42 copies of it would exceed the texel cap.
        let blends = multiplied(70, [100.0, 80.0, 64.0, 40.0]);
        let _pin = leave_vram(&rig, 1024 * MIB as u64);
        // One more whole frame of layers would exceed what is left of the VRAM budget.
        let clipped_layers = list(|b| {
            let window = PathBuilder::from_rect(Rect::from_xywh(100.0, 80.0, 64.0, 40.0).unwrap());
            let window = b.push_tiny_skia_path(&window).unwrap();
            let page = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 1974.0, 1525.0).unwrap());
            let page = b.push_tiny_skia_path(&page).unwrap();
            let mask = PaintCmd::PushMaskGroup {
                kind: MaskKind::Alpha,
                vector_mask: None,
            };
            let faded = PaintCmd::PushPassThroughLayer {
                opacity: 0.5,
                layer_blur_radius: None,
                max_bg_blur_radius: 0.0,
                roi_scene_bounds: None,
            };
            for cmd in [
                clip(window),
                mask,
                fill(page),
                PaintCmd::BeginMaskContent,
                faded,
                fill(page),
                PaintCmd::PopPassThroughLayer,
                PaintCmd::PopMaskGroup,
                PaintCmd::PopClip,
            ] {
                b.push_cmd(cmd).unwrap();
            }
        });
        // Each shadow is a line of one pixel, but its shape covers most of the screen.
        let borders = list(|b| {
            let card = PathBuilder::from_rect(Rect::from_xywh(20.0, 20.0, 1900.0, 1400.0).unwrap());
            let path = b.push_tiny_skia_path(&card).unwrap();
            for _ in 0..20 {
                b.push_cmd(PaintCmd::InnerShadow {
                    source: EffectSource::Path {
                        path,
                        fill_rule: PathFillRule::NonZero,
                        transform: Transform2D::identity(),
                    },
                    color: ColorRgba::new(0.1, 0.1, 0.1, 1.0),
                    offset: [0.0, -1.0],
                    radius: 0.0,
                    spread: 0.0,
                    blend_mode: BlendMode::Normal,
                })
                .unwrap();
            }
        });
        let row = SCREEN[0] as usize;
        for (name, dl, inked) in [
            ("blends", blends, 80 * row + 100),
            ("clipped layers", clipped_layers, 119 * row + 163),
            ("borders", borders, 1419 * row + 1000),
        ] {
            let mut found = Vec::new();
            let view = target([1.0, 0.0, 0.0], 1.0, SCREEN);
            let pixels = render(&mut rig, &dl, view, &mut found);
            assert!(found.is_empty(), "{name}: {found:?}");
            let pixels = pixels.as_chunks::<4>().0;
            assert!(pixels[inked][3] > 0, "{name}");
            assert_eq!(pixels[0], [0; 4], "{name}");
        }
    }

    #[test]
    fn blends_that_cover_the_whole_frame_still_report_the_fallback() {
        const SCREEN: [u32; 2] = [1974, 1525];
        let Some(mut rig) = Rig::new("blends_that_cover_the_whole_frame") else {
            return;
        };
        rig.budget = RequestMemoryBudget::new(64 * MIB);
        let dl = multiplied(80, [0.0, 0.0, 1974.0, 1525.0]);
        let mut found = Vec::new();
        let view = target([1.0, 0.0, 0.0], 1.0, SCREEN);
        let pixels = render(&mut rig, &dl, view, &mut found);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].code, "GpuSupersampleFallback");
        assert!(found[0].message.contains("MAX_GPU_TEXEL_OPS"), "{found:?}");
        let plain = target([1.0, 0.0, 0.0], PLAIN_SCALE, SCREEN);
        assert!(pixels == render(&mut rig, &dl, plain, &mut Vec::new()));
    }

    #[test]
    fn a_failed_double_size_pass_leaves_only_the_fallback_diagnostic() {
        const BLURS: usize = 4;
        const CLIPS: usize = 400;
        let Some(mut rig) = Rig::new("a_failed_double_size_pass") else {
            return;
        };
        rig.budget = RequestMemoryBudget::new(32 * MIB);
        // The last blur is approximated, and the clips exceed the texel cap, only at the double size.
        let dl = list(|b| {
            let square = Rect::from_xywh(10.0, 10.0, 80.0, 60.0).unwrap();
            let square = PathBuilder::from_rect(square);
            let path = b.push_tiny_skia_path(&square).unwrap();
            for _ in 0..BLURS {
                b.push_cmd(PaintCmd::PushIsolatedLayer {
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    layer_blur_radius: Some(30.0),
                    bg_blurs: Vec::new(),
                    bounds_hint: Some([0.0, 0.0, 1000.0, 700.0]),
                })
                .unwrap();
                b.push_cmd(fill(path)).unwrap();
                b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
            }
            // The page crosses each ellipse, so every clip is marked over the whole target.
            let page = Rect::from_xywh(0.0, 0.0, 1000.0, 700.0).unwrap();
            let ellipse = PathBuilder::from_oval(page).unwrap();
            let ellipse = b.push_tiny_skia_path(&ellipse).unwrap();
            let page = b
                .push_tiny_skia_path(&PathBuilder::from_rect(page))
                .unwrap();
            for _ in 0..CLIPS {
                b.push_cmd(clip(ellipse)).unwrap();
            }
            b.push_cmd(fill(page)).unwrap();
            for _ in 0..CLIPS {
                b.push_cmd(PaintCmd::PopClip).unwrap();
            }
        });
        let mut found = Vec::new();
        let double = target([2.0, 0.0, 0.0], 4.0, [2000, 1400]);
        let failed = render_display_list_to_texture(rig.resources(), &dl, double, &mut found);
        let Err(DesignError::LimitExceeded { limit, .. }) = failed else {
            panic!("the double size did not hit a limit: {found:?}");
        };
        assert_eq!(limit, "MAX_GPU_TEXEL_OPS");
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].code, "GpuBlurApproximation");

        found.clear();
        let single = target([1.0, 0.0, 0.0], 2.0, [1000, 700]);
        let pixels = render(&mut rig, &dl, single, &mut found);
        assert!(pixels.iter().any(|&byte| byte > 0));
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].code, "GpuSupersampleFallback");
        assert!(found[0].message.contains("MAX_GPU_TEXEL_OPS"), "{found:?}");
        assert_eq!(rig.budget.current_bytes(), 0);
    }

    #[test]
    fn tight_256mib_budget_retires_2x_before_1x_fallback_and_before_readback() {
        let Some(mut rig) = Rig::new("tight_256mib_budget_retires_2x") else {
            return;
        };
        rig.budget = RequestMemoryBudget::new(64 * MIB);
        let _pin = leave_vram(&rig, WASM_VRAM_BUDGET_BYTES);

        // F245 case 1: 1200x900 with a full-frame isolated layer overflows 256 MiB at 2x,
        // retires the 2x submission, trims the pool, and succeeds at 1x.
        let dl_layer = list(|b| {
            let rect = Rect::from_xywh(0.0, 0.0, 1200.0, 900.0).unwrap();
            let path = b
                .push_tiny_skia_path(&PathBuilder::from_rect(rect))
                .unwrap();
            b.push_cmd(PaintCmd::PushIsolatedLayer {
                opacity: 0.5,
                blend_mode: BlendMode::Normal,
                layer_blur_radius: None,
                bg_blurs: Vec::new(),
                bounds_hint: Some([0.0, 0.0, 1200.0, 900.0]),
            })
            .unwrap();
            b.push_cmd(fill(path)).unwrap();
            b.push_cmd(PaintCmd::PopIsolatedLayer).unwrap();
        });
        let mut found = Vec::new();
        let fallback = render_display_list_to_rgba_blocking(
            rig.resources(),
            &dl_layer,
            target([1.0, 0.0, 0.0], 1.0, [1200, 900]),
            &mut found,
        );
        assert_eq!(fallback.unwrap().0.len(), 1200 * 900 * 4);
        assert!(
            found.iter().any(|d| d.code == "GpuSupersampleFallback"),
            "{found:?}"
        );
        rig.resources().pool.trim();

        // F245 case 2: 1440x870 fits 256 MiB at 2x, retires and trims before readback staging.
        found.clear();
        let dl_plain = list(|b| {
            let rect = Rect::from_xywh(0.0, 0.0, 1440.0, 870.0).unwrap();
            let path = b
                .push_tiny_skia_path(&PathBuilder::from_rect(rect))
                .unwrap();
            b.push_cmd(fill(path)).unwrap();
        });
        let readback = render_display_list_to_rgba_blocking(
            rig.resources(),
            &dl_plain,
            target([1.0, 0.0, 0.0], 1.0, [1440, 870]),
            &mut found,
        );
        assert_eq!(readback.unwrap().0.len(), 1440 * 870 * 4);
        assert!(found.is_empty(), "{found:?}");
    }
}
