//! Render pipelines, bind group layouts and fallback bindings for the WGSL modules.
//!
//! Depth 0.0 means inside every active clip and 1.0 means outside; stencil is 0 between draws.
//! `vs_stencil`/`vs_cover` pipelines read [`PosVertex`]; fullscreen ones draw vertices `0..3` bufferless.
//! Every bind group of a pipeline's layout must be set, using [`GpuDummies`] for unused slots.

use std::num::NonZeroU64;

use wgpu::{CompareFunction as Compare, StencilOperation as StencilOp};

use super::curve_rows::ROW_LAYOUT;
use super::final_resolve::FinalResolvePipelines;
use super::pack::{BlurUniform, CompositeUniform, MorphUniform, PaintUniform, PosVertex};
use super::replay_draw::BooleanPipelines;
use super::replay_effects::{CanvasPipelines, LatticePipelines, LayerPipelines, TentPipelines};
use super::shaders;
use crate::error::{DesignError, DesignResult};
use crate::raster::exact::gradient::GradientTable;

pub const MSAA_SAMPLES: u32 = 4;
pub const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
pub const COVERAGE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;
pub const DEPTH_STENCIL_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth24PlusStencil8;
pub const WINDING_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R16Float;
pub const WINDING_CARRY_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Float;
pub const SUM_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub const DELTA_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Sint;

/// Smallest stride between packed [`PaintUniform`] records; WebGPU never requires more than 256.
pub const PAINT_UNIFORM_MIN_STRIDE: u32 = 256;
const _: () = assert!(PaintUniform::SIZE <= PAINT_UNIFORM_MIN_STRIDE as usize);

const NONZERO_MASK: u32 = 0xFF;
const EVEN_ODD_MASK: u32 = 0x01;
/// The stencil bit of samples that an earlier glyph of a run covers; it is also the reference of the commit.
pub const RUN_COVERED: u32 = 0x80;
const RUN_WINDING_MASK: u32 = NONZERO_MASK & !RUN_COVERED;

/// Stride for `ByteWriter::pad_to`; draw `i` passes dynamic offset `i * stride` for group 0.
pub fn paint_uniform_stride(limits: &wgpu::Limits) -> u32 {
    limits
        .min_uniform_buffer_offset_alignment
        .max(PAINT_UNIFORM_MIN_STRIDE)
}

/// Binds one [`PaintUniform`] window; binding the whole buffer would reject every non-zero offset.
pub fn paint_uniform_binding(buffer: &wgpu::Buffer) -> wgpu::BindingResource<'_> {
    wgpu::BindingResource::Buffer(wgpu::BufferBinding {
        buffer,
        offset: 0,
        size: binding_size(PaintUniform::SIZE),
    })
}

/// The same pipeline with and without the depth-clip test.
#[derive(Debug)]
pub struct ClipPair<T> {
    /// Draws only samples whose depth is still 0.0.
    pub clipped: T,
    /// Ignores the depth attachment's contents.
    pub unclipped: T,
}

impl<T> ClipPair<T> {
    pub(super) fn new(build: impl Fn(Compare) -> T) -> Self {
        Self {
            clipped: build(Compare::Equal),
            unclipped: build(Compare::Always),
        }
    }

    pub fn select(&self, clip_active: bool) -> &T {
        if clip_active {
            &self.clipped
        } else {
            &self.unclipped
        }
    }
}

/// Bind group layouts in WGSL `@group`/`@binding` order.
#[derive(Debug)]
pub struct GpuBindGroupLayouts {
    /// `(PaintUniform @ dynamic offset)`; see [`paint_uniform_binding`].
    pub stencil_bg0_bgl: wgpu::BindGroupLayout,
    /// `(winding_msaa, accum_rg16f)`
    pub stencil_bg1_winding_bgl: wgpu::BindGroupLayout,
    /// `(PaintUniform @ dynamic offset, gradient_table, noise_tile)`; see [`paint_uniform_binding`].
    pub paint_bg0_bgl: wgpu::BindGroupLayout,
    /// `(img_tex, img_sampler, unused, winding_msaa)`
    pub paint_bg1_bgl: wgpu::BindGroupLayout,
    /// `(backdrop_msaa, backdrop_1x)`
    pub blend_bg2_bgl: wgpu::BindGroupLayout,
    /// `(BlurUniform, weights)`
    pub blur_bg0_bgl: wgpu::BindGroupLayout,
    /// `(src_tex, orig_tex, delta_sint_tex, lin_sampler)`
    pub blur_bg1_bgl: wgpu::BindGroupLayout,
    /// `(MorphUniform)`
    pub morph_bg0_bgl: wgpu::BindGroupLayout,
    /// `(src_alpha_tex)`
    pub morph_bg1_bgl: wgpu::BindGroupLayout,
    /// `(CompositeUniform)`
    pub composite_bg0_bgl: wgpu::BindGroupLayout,
    /// `(tex_a, tex_b, tex_c_msaa, tex_sampler)`
    pub composite_bg1_bgl: wgpu::BindGroupLayout,
}

impl GpuBindGroupLayouts {
    fn new(device: &wgpu::Device) -> Self {
        let layout = |label, types: &[wgpu::BindingType]| bind_group_layout(device, label, types);
        let sampler = wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering);
        let float = texture_type(wgpu::TextureSampleType::Float { filterable: true }, false);
        let msaa = texture_type(wgpu::TextureSampleType::Float { filterable: false }, true);
        let sint = texture_type(wgpu::TextureSampleType::Sint, false);
        let uint = texture_type(wgpu::TextureSampleType::Uint, false);
        let paint_uniform = uniform_type(PaintUniform::SIZE, true);
        Self {
            stencil_bg0_bgl: layout("stencil_bg0", &[paint_uniform]),
            stencil_bg1_winding_bgl: layout("stencil_bg1_winding", &[msaa, msaa]),
            paint_bg0_bgl: layout(
                "paint_bg0",
                &[
                    paint_uniform,
                    storage_type(GradientTable::STORAGE_BYTES),
                    uint,
                ],
            ),
            paint_bg1_bgl: layout("paint_bg1", &[float, sampler, float, msaa]),
            blend_bg2_bgl: layout("blend_bg2", &[msaa, float]),
            blur_bg0_bgl: layout(
                "blur_bg0",
                &[
                    uniform_type(BlurUniform::SIZE, false),
                    storage_type(size_of::<f32>()),
                ],
            ),
            blur_bg1_bgl: layout("blur_bg1", &[float, float, sint, sampler]),
            morph_bg0_bgl: layout("morph_bg0", &[uniform_type(MorphUniform::SIZE, false)]),
            morph_bg1_bgl: layout("morph_bg1", &[float]),
            composite_bg0_bgl: layout(
                "composite_bg0",
                &[uniform_type(CompositeUniform::SIZE, false)],
            ),
            composite_bg1_bgl: layout("composite_bg1", &[float, float, msaa, sampler]),
        }
    }
}

/// Zero-filled 1x1 textures and a storage buffer for bindings a draw does not read.
#[derive(Debug)]
pub struct GpuDummies {
    pub dummy_rgba_1x: wgpu::TextureView,
    pub dummy_r8_1x: wgpu::TextureView,
    pub dummy_rgba16sint_1x: wgpu::TextureView,
    pub dummy_msaa_4x_rgba: wgpu::TextureView,
    pub dummy_msaa_4x_r16f: wgpu::TextureView,
    pub dummy_msaa_4x_rg16f: wgpu::TextureView,
    /// Large enough for a [`GradientTable`]; stands in for `gradient_table` and `weights`.
    pub dummy_storage: wgpu::Buffer,
}

impl GpuDummies {
    fn new(device: &wgpu::Device) -> Self {
        let texture = |label, format, samples| dummy_texture(device, label, format, samples);
        Self {
            dummy_rgba_1x: texture("dummy_rgba_1x", COLOR_FORMAT, 1),
            dummy_r8_1x: texture("dummy_r8_1x", COVERAGE_FORMAT, 1),
            dummy_rgba16sint_1x: texture("dummy_rgba16sint_1x", DELTA_FORMAT, 1),
            dummy_msaa_4x_rgba: texture("dummy_msaa_4x_rgba", COLOR_FORMAT, MSAA_SAMPLES),
            dummy_msaa_4x_r16f: texture("dummy_msaa_4x_r16f", WINDING_FORMAT, MSAA_SAMPLES),
            dummy_msaa_4x_rg16f: texture("dummy_msaa_4x_rg16f", WINDING_CARRY_FORMAT, MSAA_SAMPLES),
            dummy_storage: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("dummy_storage"),
                size: GradientTable::STORAGE_BYTES as u64,
                usage: wgpu::BufferUsages::STORAGE,
                mapped_at_creation: false,
            }),
        }
    }
}

/// Draws the rows of a path with the stencil or blend state of the fan pipeline of the same name.
#[derive(Debug)]
pub struct RowPipelines {
    pub nonzero_4x: wgpu::RenderPipeline,
    pub evenodd_4x: wgpu::RenderPipeline,
    pub run_4x: wgpu::RenderPipeline,
    pub nonzero_r8_4x: wgpu::RenderPipeline,
    pub evenodd_r8_4x: wgpu::RenderPipeline,
    pub high_winding_r16f_4x: wgpu::RenderPipeline,
}

/// Every pipeline of the renderer; `_4x` targets are multisampled and `_1x` targets are not.
#[derive(Debug)]
pub struct GpuPipelines {
    pub layouts: GpuBindGroupLayouts,
    pub dummies: GpuDummies,
    pub linear_clamp_sampler: wgpu::Sampler,
    pub nearest_clamp_sampler: wgpu::Sampler,

    /// Stencil fans for passes with an `Rgba8Unorm` color attachment.
    pub stencil_nonzero_4x: wgpu::RenderPipeline,
    pub stencil_evenodd_4x: wgpu::RenderPipeline,
    /// Rows next to the fans, which they must follow or precede in the same pass.
    pub rows: RowPipelines,
    /// Winds glyphs of a run below [`RUN_COVERED`].
    pub stencil_run_4x: wgpu::RenderPipeline,
    /// Turns any winding below [`RUN_COVERED`] into that bit, which must be the stencil reference.
    pub stencil_run_commit_4x: wgpu::RenderPipeline,
    /// Stencil fans for passes with an `R8Unorm` color attachment.
    pub stencil_nonzero_r8_4x: wgpu::RenderPipeline,
    pub stencil_evenodd_r8_4x: wgpu::RenderPipeline,
    pub high_winding_r16f_4x: wgpu::RenderPipeline,
    pub high_winding_carry_rg16f_4x: wgpu::RenderPipeline,
    /// Sets stencil to 1 where the float winding is non-zero, so any stencil cover can follow.
    pub high_winding_to_stencil_4x: wgpu::RenderPipeline,

    /// Clip marks: write depth 1.0 on rejected samples; the 8-bit ones also reset the stencil.
    pub depth_clip_normal_8bit_4x: wgpu::RenderPipeline,
    pub depth_clip_inverted_8bit_4x: wgpu::RenderPipeline,
    pub depth_clip_normal_hw_4x: wgpu::RenderPipeline,
    pub depth_clip_inverted_hw_4x: wgpu::RenderPipeline,

    /// Direct covers take only solids and images whose stored alpha is 0 or 255 everywhere; stencil covers reset the stencil under the quad.
    pub cover_direct_stencil_4x: ClipPair<wgpu::RenderPipeline>,
    /// Images that are read per sample.
    pub cover_direct_texels_stencil_4x: ClipPair<wgpu::RenderPipeline>,
    pub cover_direct_hw_4x: ClipPair<wgpu::RenderPipeline>,
    /// Blend covers read the backdrop and replace it.
    pub cover_blend_stencil_4x: ClipPair<wgpu::RenderPipeline>,
    /// Ignores the stencil, because the quad is the whole shape.
    pub cover_blend_quad_4x: ClipPair<wgpu::RenderPipeline>,
    /// The samples of a Boolean's mask stand in for a winding.
    pub cover_blend_hw_4x: ClipPair<wgpu::RenderPipeline>,
    pub composite_blend_1x: wgpu::RenderPipeline,
    /// Unclipped covers into `R8Unorm`; draw them with an opaque white solid paint.
    pub boolean_leaf_r8_4x: wgpu::RenderPipeline,
    pub boolean_leaf_hw_r8_4x: wgpu::RenderPipeline,

    pub blur_rgba_1x: wgpu::RenderPipeline,
    pub blur_alpha_1x: wgpu::RenderPipeline,
    /// Leaves out what lies beyond the texture and rounds nothing.
    pub blur_covered_1x: wgpu::RenderPipeline,
    pub blur_passthrough_delta_h_1x: wgpu::RenderPipeline,
    pub blur_passthrough_delta_v_1x: wgpu::RenderPipeline,
    pub blur_downsample_2x_rgba: wgpu::RenderPipeline,
    pub blur_downsample_2x_alpha: wgpu::RenderPipeline,
    pub blur_upsample_linear_rgba: wgpu::RenderPipeline,
    pub blur_upsample_linear_alpha: wgpu::RenderPipeline,

    pub morph_dilate_h: wgpu::RenderPipeline,
    pub morph_dilate_v: wgpu::RenderPipeline,
    pub morph_erode_h: wgpu::RenderPipeline,
    pub morph_erode_v: wgpu::RenderPipeline,

    /// Lerps inside the stencil; high-winding nodes run `high_winding_to_stencil_4x` first.
    pub bg_blur_lerp_msaa_4x: ClipPair<wgpu::RenderPipeline>,
    /// Lerps over the whole target without a stencil test.
    pub bg_blur_lerp_full_4x: ClipPair<wgpu::RenderPipeline>,
    /// Writes 1x pixels to the samples of the texels that a blurred pass-through layer changed.
    pub overwrite_changed_4x: ClipPair<wgpu::RenderPipeline>,
    pub layer_over_1x: wgpu::RenderPipeline,
    pub divide_coverage_1x: wgpu::RenderPipeline,
    pub mask_subtract_r8_1x: wgpu::RenderPipeline,
    pub shadow_tint_knockout_1x: wgpu::RenderPipeline,
    /// Writes the tinted shadow without blending, for a later advanced blend.
    pub shadow_tint_knockout_replace_1x: wgpu::RenderPipeline,
    pub resolve_msaa_rgba_1x: wgpu::RenderPipeline,
    pub resolve_msaa_r8_1x: wgpu::RenderPipeline,
    pub present_rgba8_1x: wgpu::RenderPipeline,
    pub final_resolve: FinalResolvePipelines,
    pub tent: TentPipelines,
    pub lattice: LatticePipelines,
    pub canvas: CanvasPipelines,
    pub layer: LayerPipelines,
    pub boolean: BooleanPipelines,

    composite_module: wgpu::ShaderModule,
    composite_layout: wgpu::PipelineLayout,
}

impl GpuPipelines {
    /// Compile errors reach the active error scope, else `GpuContext::first_uncaptured_error`.
    pub fn new(device: &wgpu::Device) -> Self {
        let layouts = GpuBindGroupLayouts::new(device);
        let module = |label, source: &'static str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            })
        };
        let stencil_module = module("stencil.wgsl", shaders::STENCIL_WGSL);
        let paint_module = module("paint.wgsl", shaders::PAINT_WGSL);
        let blend_module = module("blend.wgsl", shaders::BLEND_WGSL);
        let blur_module = module("blur.wgsl", shaders::BLUR_WGSL);
        let morph_module = module("morph.wgsl", shaders::MORPH_WGSL);
        let composite_module = module("composite.wgsl", shaders::COMPOSITE_WGSL);

        let l = &layouts;
        let layout = |label, groups: &[&wgpu::BindGroupLayout]| {
            let groups: Vec<_> = groups.iter().copied().map(Some).collect();
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &groups,
                immediate_size: 0,
            })
        };
        let stencil_layout = layout("stencil", &[&l.stencil_bg0_bgl]);
        let winding_layout = layout("winding", &[&l.stencil_bg0_bgl, &l.stencil_bg1_winding_bgl]);
        let paint_layout = layout("paint", &[&l.paint_bg0_bgl, &l.paint_bg1_bgl]);
        let blend_layout = layout(
            "blend",
            &[&l.paint_bg0_bgl, &l.paint_bg1_bgl, &l.blend_bg2_bgl],
        );
        let blur_layout = layout("blur", &[&l.blur_bg0_bgl, &l.blur_bg1_bgl]);
        let morph_layout = layout("morph", &[&l.morph_bg0_bgl, &l.morph_bg1_bgl]);
        let composite_layout = layout("composite", &[&l.composite_bg0_bgl, &l.composite_bg1_bgl]);

        let fan = Program::vertices(&stencil_module, &stencil_layout, "vs_stencil");
        let rows = Program {
            buffers: &[Some(ROW_LAYOUT)],
            ..Program::fullscreen(&stencil_module, &stencil_layout, "vs_curve_row")
        };
        let clip = Program::fullscreen(&stencil_module, &stencil_layout, "vs_fullscreen_depth");
        let winding = Program::fullscreen(&stencil_module, &winding_layout, "vs_fullscreen_depth");
        let paint = Program::vertices(&paint_module, &paint_layout, "vs_cover");
        let blend = Program::vertices(&blend_module, &blend_layout, "vs_cover");
        let blur = Program::fullscreen(&blur_module, &blur_layout, "vs_fullscreen");
        let morph = Program::fullscreen(&morph_module, &morph_layout, "vs_fullscreen");
        let composite = Program::fullscreen(&composite_module, &composite_layout, "vs_fullscreen");

        let src_over = Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
        let ignore_stencil = wgpu::StencilState::default();

        // Fans and clip marks share a pass with a color attachment they must not touch.
        let mark = |label, program: &Program<'_>, fragment, format, depth_stencil| {
            let target = Target::msaa(format)
                .write_mask(wgpu::ColorWrites::empty())
                .depth_stencil(depth_stencil);
            program.pipeline(device, label, fragment, target)
        };
        let stencil_fan = |label, format, stencil| {
            let state = depth_stencil(Compare::Always, false, stencil);
            mark(label, &fan, "fs_no_color", format, state)
        };
        let row_fan = |label, format, stencil| {
            let state = depth_stencil(Compare::Always, false, stencil);
            mark(label, &rows, "fs_curve_row", format, state)
        };
        let clip_8bit = |label, rejected| {
            let state = depth_stencil(Compare::Always, true, resetting_stencil(rejected));
            mark(label, &clip, "fs_no_color", COLOR_FORMAT, state)
        };
        let clip_hw = |label, fragment| {
            let state = depth_stencil(Compare::Always, true, ignore_stencil.clone());
            mark(label, &winding, fragment, COLOR_FORMAT, state)
        };
        let cover =
            |label, program: &Program<'_>, fragment, blend, stencil: &wgpu::StencilState| {
                ClipPair::new(|depth_compare| {
                    let state = depth_stencil(depth_compare, false, stencil.clone());
                    let target = Target::msaa(COLOR_FORMAT).blend(blend).depth_stencil(state);
                    program.pipeline(device, label, fragment, target)
                })
            };
        let pass_1x = |label, program: &Program<'_>, fragment, format| {
            program.pipeline(device, label, fragment, Target::single(format))
        };
        let blur_1x = |label, fragment, format| pass_1x(label, &blur, fragment, format);
        let morph_1x = |label, fragment| pass_1x(label, &morph, fragment, COVERAGE_FORMAT);
        let composite_1x = |label, fragment, format| pass_1x(label, &composite, fragment, format);
        let covered = resetting_stencil(Compare::NotEqual);

        Self {
            linear_clamp_sampler: sampler(device, "linear_clamp_sampler", wgpu::FilterMode::Linear),
            nearest_clamp_sampler: sampler(
                device,
                "nearest_clamp_sampler",
                wgpu::FilterMode::Nearest,
            ),
            dummies: GpuDummies::new(device),

            stencil_nonzero_4x: stencil_fan("stencil_nonzero_4x", COLOR_FORMAT, nonzero_fan()),
            stencil_evenodd_4x: stencil_fan("stencil_evenodd_4x", COLOR_FORMAT, even_odd_fan()),
            rows: RowPipelines {
                nonzero_4x: row_fan("rows_nonzero_4x", COLOR_FORMAT, nonzero_fan()),
                evenodd_4x: row_fan("rows_evenodd_4x", COLOR_FORMAT, even_odd_fan()),
                run_4x: row_fan("rows_run_4x", COLOR_FORMAT, run_fan()),
                nonzero_r8_4x: row_fan("rows_nonzero_r8_4x", COVERAGE_FORMAT, nonzero_fan()),
                evenodd_r8_4x: row_fan("rows_evenodd_r8_4x", COVERAGE_FORMAT, even_odd_fan()),
                high_winding_r16f_4x: rows.pipeline(
                    device,
                    "rows_high_winding_r16f_4x",
                    "fs_curve_row_r16f",
                    Target::msaa(WINDING_FORMAT).blend(Some(ADDITIVE)),
                ),
            },
            stencil_run_4x: stencil_fan("stencil_run_4x", COLOR_FORMAT, run_fan()),
            stencil_run_commit_4x: stencil_fan("stencil_run_commit_4x", COLOR_FORMAT, run_commit()),
            stencil_nonzero_r8_4x: stencil_fan(
                "stencil_nonzero_r8_4x",
                COVERAGE_FORMAT,
                nonzero_fan(),
            ),
            stencil_evenodd_r8_4x: stencil_fan(
                "stencil_evenodd_r8_4x",
                COVERAGE_FORMAT,
                even_odd_fan(),
            ),
            high_winding_r16f_4x: fan.pipeline(
                device,
                "high_winding_r16f_4x",
                "fs_high_winding_r16f",
                Target::msaa(WINDING_FORMAT).blend(Some(ADDITIVE)),
            ),
            high_winding_carry_rg16f_4x: winding.pipeline(
                device,
                "high_winding_carry_rg16f_4x",
                "fs_high_winding_carry",
                Target::msaa(WINDING_CARRY_FORMAT),
            ),
            // The inverted-clip fragment keeps exactly the samples inside the path.
            high_winding_to_stencil_4x: mark(
                "high_winding_to_stencil_4x",
                &winding,
                "fs_high_winding_clip_inverted",
                COLOR_FORMAT,
                depth_stencil(
                    Compare::Always,
                    false,
                    stencil_state(NONZERO_MASK, [StencilOp::IncrementClamp; 2]),
                ),
            ),

            depth_clip_normal_8bit_4x: clip_8bit("depth_clip_normal_8bit_4x", Compare::Equal),
            depth_clip_inverted_8bit_4x: clip_8bit(
                "depth_clip_inverted_8bit_4x",
                Compare::NotEqual,
            ),
            depth_clip_normal_hw_4x: clip_hw(
                "depth_clip_normal_hw_4x",
                "fs_high_winding_clip_normal",
            ),
            depth_clip_inverted_hw_4x: clip_hw(
                "depth_clip_inverted_hw_4x",
                "fs_high_winding_clip_inverted",
            ),

            cover_direct_stencil_4x: cover(
                "cover_direct_stencil_4x",
                &paint,
                "fs_paint_direct",
                src_over,
                &covered,
            ),
            cover_direct_texels_stencil_4x: cover(
                "cover_direct_texels_stencil_4x",
                &paint,
                "fs_paint_direct_texels",
                src_over,
                &covered,
            ),
            cover_direct_hw_4x: cover(
                "cover_direct_hw_4x",
                &paint,
                "fs_paint_direct_high_winding",
                src_over,
                &ignore_stencil,
            ),
            cover_blend_stencil_4x: cover(
                "cover_blend_stencil_4x",
                &blend,
                "fs_paint_blend_msaa",
                None,
                &covered,
            ),
            cover_blend_quad_4x: cover(
                "cover_blend_quad_4x",
                &blend,
                "fs_paint_blend_msaa",
                None,
                &ignore_stencil,
            ),
            cover_blend_hw_4x: cover(
                "cover_blend_hw_4x",
                &blend,
                "fs_paint_blend_high_winding",
                None,
                &ignore_stencil,
            ),
            composite_blend_1x: pass_1x(
                "composite_blend_1x",
                &blend,
                "fs_composite_blend_1x",
                COLOR_FORMAT,
            ),
            boolean_leaf_r8_4x: paint.pipeline(
                device,
                "boolean_leaf_r8_4x",
                "fs_paint_direct",
                Target::msaa(COVERAGE_FORMAT).depth_stencil(depth_stencil(
                    Compare::Always,
                    false,
                    covered.clone(),
                )),
            ),
            boolean_leaf_hw_r8_4x: paint.pipeline(
                device,
                "boolean_leaf_hw_r8_4x",
                "fs_paint_direct_high_winding",
                Target::msaa(COVERAGE_FORMAT).depth_stencil(depth_stencil(
                    Compare::Always,
                    false,
                    ignore_stencil.clone(),
                )),
            ),

            blur_rgba_1x: blur_1x("blur_rgba_1x", "fs_blur_rgba", COLOR_FORMAT),
            blur_covered_1x: blur_1x("blur_covered_1x", "fs_blur_covered", SUM_FORMAT),
            blur_alpha_1x: blur_1x("blur_alpha_1x", "fs_blur_alpha", COVERAGE_FORMAT),
            blur_passthrough_delta_h_1x: blur_1x(
                "blur_passthrough_delta_h_1x",
                "fs_passthrough_delta_h",
                DELTA_FORMAT,
            ),
            blur_passthrough_delta_v_1x: blur_1x(
                "blur_passthrough_delta_v_1x",
                "fs_passthrough_delta_v",
                COLOR_FORMAT,
            ),
            blur_downsample_2x_rgba: blur_1x(
                "blur_downsample_2x_rgba",
                "fs_downsample_blur_2x",
                COLOR_FORMAT,
            ),
            blur_downsample_2x_alpha: blur_1x(
                "blur_downsample_2x_alpha",
                "fs_downsample_blur_2x",
                COVERAGE_FORMAT,
            ),
            blur_upsample_linear_rgba: blur_1x(
                "blur_upsample_linear_rgba",
                "fs_upsample_linear",
                COLOR_FORMAT,
            ),
            blur_upsample_linear_alpha: blur_1x(
                "blur_upsample_linear_alpha",
                "fs_upsample_linear",
                COVERAGE_FORMAT,
            ),

            morph_dilate_h: morph_1x("morph_dilate_h", "fs_dilate_h"),
            morph_dilate_v: morph_1x("morph_dilate_v", "fs_dilate_v"),
            morph_erode_h: morph_1x("morph_erode_h", "fs_erode_h"),
            morph_erode_v: morph_1x("morph_erode_v", "fs_erode_v"),

            bg_blur_lerp_msaa_4x: cover(
                "bg_blur_lerp_msaa_4x",
                &composite,
                "fs_bg_blur_lerp_msaa",
                None,
                &covered,
            ),
            bg_blur_lerp_full_4x: cover(
                "bg_blur_lerp_full_4x",
                &composite,
                "fs_bg_blur_lerp_msaa",
                None,
                &ignore_stencil,
            ),
            overwrite_changed_4x: cover(
                "overwrite_changed_4x",
                &composite,
                "fs_overwrite_changed",
                None,
                &ignore_stencil,
            ),
            layer_over_1x: composite_1x("layer_over_1x", "fs_layer_over", COLOR_FORMAT),
            divide_coverage_1x: composite_1x(
                "divide_coverage_1x",
                "fs_divide_coverage",
                COLOR_FORMAT,
            ),
            mask_subtract_r8_1x: composite_1x(
                "mask_subtract_r8_1x",
                "fs_mask_subtract",
                COVERAGE_FORMAT,
            ),
            shadow_tint_knockout_1x: composite.pipeline(
                device,
                "shadow_tint_knockout_1x",
                "fs_shadow_tint_knockout",
                Target::single(COLOR_FORMAT).blend(src_over),
            ),
            shadow_tint_knockout_replace_1x: composite_1x(
                "shadow_tint_knockout_replace_1x",
                "fs_shadow_tint_knockout",
                COLOR_FORMAT,
            ),
            resolve_msaa_rgba_1x: composite_1x(
                "resolve_msaa_rgba_1x",
                "fs_resolve_msaa_rgba",
                COLOR_FORMAT,
            ),
            resolve_msaa_r8_1x: composite_1x(
                "resolve_msaa_r8_1x",
                "fs_resolve_msaa_rgba",
                COVERAGE_FORMAT,
            ),
            present_rgba8_1x: composite_1x("present_rgba8_1x", "fs_present", COLOR_FORMAT),
            final_resolve: FinalResolvePipelines::new(device),
            tent: TentPipelines::new(device),
            lattice: LatticePipelines::new(device),
            canvas: CanvasPipelines::new(device),
            layer: LayerPipelines::new(device),
            boolean: BooleanPipelines::new(device),

            layouts,
            composite_module,
            composite_layout,
        }
    }

    /// Present pipeline for a surface format, which keeps rgb within alpha; sRGB formats would encode the bytes twice.
    pub fn create_present_pipeline(
        &self,
        device: &wgpu::Device,
        surface_format: wgpu::TextureFormat,
    ) -> DesignResult<wgpu::RenderPipeline> {
        match surface_format {
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Bgra8Unorm => {
                let program = Program::fullscreen(
                    &self.composite_module,
                    &self.composite_layout,
                    "vs_fullscreen",
                );
                let target = Target::single(surface_format);
                Ok(program.pipeline(device, "present_surface", "fs_present_canvas", target))
            }
            other => Err(DesignError::UnsupportedFeature(format!(
                "GPU surface format {other:?} cannot present 8-bit unorm pixels unchanged"
            ))),
        }
    }
}

const ADDITIVE: wgpu::BlendState = {
    let add = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    };
    wgpu::BlendState {
        color: add,
        alpha: add,
    }
};

/// One module, layout and vertex entry point shared by a family of pipelines.
pub(super) struct Program<'a> {
    module: &'a wgpu::ShaderModule,
    layout: &'a wgpu::PipelineLayout,
    vertex: &'static str,
    buffers: &'static [Option<wgpu::VertexBufferLayout<'static>>],
}

const POSITIONS: &[Option<wgpu::VertexBufferLayout<'static>>] = &[Some(wgpu::VertexBufferLayout {
    array_stride: PosVertex::SIZE as u64,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &[wgpu::VertexAttribute {
        format: wgpu::VertexFormat::Float32x2,
        offset: 0,
        shader_location: 0,
    }],
})];

impl<'a> Program<'a> {
    fn vertices(
        module: &'a wgpu::ShaderModule,
        layout: &'a wgpu::PipelineLayout,
        vertex: &'static str,
    ) -> Self {
        Self {
            module,
            layout,
            vertex,
            buffers: POSITIONS,
        }
    }

    pub(super) fn fullscreen(
        module: &'a wgpu::ShaderModule,
        layout: &'a wgpu::PipelineLayout,
        vertex: &'static str,
    ) -> Self {
        Self {
            buffers: &[],
            ..Self::vertices(module, layout, vertex)
        }
    }

    pub(super) fn pipeline(
        &self,
        device: &wgpu::Device,
        label: &str,
        fragment: &str,
        target: Target,
    ) -> wgpu::RenderPipeline {
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(self.layout),
            vertex: wgpu::VertexState {
                module: self.module,
                entry_point: Some(self.vertex),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: self.buffers,
            },
            // Never culled: the stencil and high-winding fans need both orientations.
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: target.depth_stencil,
            multisample: wgpu::MultisampleState {
                count: target.samples,
                ..Default::default()
            },
            fragment: Some(wgpu::FragmentState {
                module: self.module,
                entry_point: Some(fragment),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(target.color)],
            }),
            multiview_mask: None,
            cache: None,
        })
    }
}

/// Attachment state of one pipeline; the default is an unblended full write.
pub(super) struct Target {
    color: wgpu::ColorTargetState,
    samples: u32,
    depth_stencil: Option<wgpu::DepthStencilState>,
}

impl Target {
    pub(super) fn single(format: wgpu::TextureFormat) -> Self {
        Self {
            color: format.into(),
            samples: 1,
            depth_stencil: None,
        }
    }

    pub(super) fn msaa(format: wgpu::TextureFormat) -> Self {
        Self {
            samples: MSAA_SAMPLES,
            ..Self::single(format)
        }
    }

    pub(super) fn blend(mut self, blend: Option<wgpu::BlendState>) -> Self {
        self.color.blend = blend;
        self
    }

    fn write_mask(mut self, write_mask: wgpu::ColorWrites) -> Self {
        self.color.write_mask = write_mask;
        self
    }

    pub(super) fn depth_stencil(mut self, state: wgpu::DepthStencilState) -> Self {
        self.depth_stencil = Some(state);
        self
    }
}

pub(super) fn depth_stencil(
    depth_compare: Compare,
    depth_write: bool,
    stencil: wgpu::StencilState,
) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format: DEPTH_STENCIL_FORMAT,
        depth_write_enabled: Some(depth_write),
        depth_compare: Some(depth_compare),
        stencil,
        bias: wgpu::DepthBiasState::default(),
    }
}

/// Applies `[front, back]` to every rasterized sample; only paired with an `Always` depth test.
fn stencil_state(write_mask: u32, [front, back]: [StencilOp; 2]) -> wgpu::StencilState {
    let face = |pass_op| wgpu::StencilFaceState {
        pass_op,
        ..wgpu::StencilFaceState::IGNORE
    };
    wgpu::StencilState {
        front: face(front),
        back: face(back),
        read_mask: NONZERO_MASK,
        write_mask,
    }
}

fn nonzero_fan() -> wgpu::StencilState {
    let ops = [StencilOp::IncrementWrap, StencilOp::DecrementWrap];
    stencil_state(NONZERO_MASK, ops)
}

fn run_fan() -> wgpu::StencilState {
    wgpu::StencilState {
        write_mask: RUN_WINDING_MASK,
        ..nonzero_fan()
    }
}

fn run_commit() -> wgpu::StencilState {
    let face = wgpu::StencilFaceState {
        compare: Compare::NotEqual,
        pass_op: StencilOp::Replace,
        ..wgpu::StencilFaceState::IGNORE
    };
    wgpu::StencilState {
        front: face,
        back: face,
        read_mask: RUN_WINDING_MASK,
        write_mask: NONZERO_MASK,
    }
}

fn even_odd_fan() -> wgpu::StencilState {
    stencil_state(EVEN_ODD_MASK, [StencilOp::Invert; 2])
}

/// Tests against reference 0 and zeroes the stencil whether the sample passes, fails or is clipped.
fn resetting_stencil(compare: Compare) -> wgpu::StencilState {
    let face = wgpu::StencilFaceState {
        compare,
        fail_op: StencilOp::Zero,
        depth_fail_op: StencilOp::Zero,
        pass_op: StencilOp::Zero,
    };
    wgpu::StencilState {
        front: face,
        back: face,
        read_mask: NONZERO_MASK,
        write_mask: NONZERO_MASK,
    }
}

fn binding_size(bytes: usize) -> Option<NonZeroU64> {
    NonZeroU64::new(bytes as u64)
}

pub(super) fn uniform_type(size: usize, has_dynamic_offset: bool) -> wgpu::BindingType {
    wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Uniform,
        has_dynamic_offset,
        min_binding_size: binding_size(size),
    }
}

pub(super) fn storage_type(element_size: usize) -> wgpu::BindingType {
    wgpu::BindingType::Buffer {
        ty: wgpu::BufferBindingType::Storage { read_only: true },
        has_dynamic_offset: false,
        min_binding_size: binding_size(element_size),
    }
}

pub(super) fn texture_type(
    sample_type: wgpu::TextureSampleType,
    multisampled: bool,
) -> wgpu::BindingType {
    wgpu::BindingType::Texture {
        sample_type,
        view_dimension: wgpu::TextureViewDimension::D2,
        multisampled,
    }
}

/// Binds `types` at 0, 1, 2, ...; only uniforms are visible to the vertex stage.
pub(super) fn bind_group_layout(
    device: &wgpu::Device,
    label: &str,
    types: &[wgpu::BindingType],
) -> wgpu::BindGroupLayout {
    let entries: Vec<_> = (0..)
        .zip(types)
        .map(|(binding, &ty)| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: match ty {
                wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    ..
                } => wgpu::ShaderStages::VERTEX_FRAGMENT,
                _ => wgpu::ShaderStages::FRAGMENT,
            },
            ty,
            count: None,
        })
        .collect();
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(label),
        entries: &entries,
    })
}

fn sampler(device: &wgpu::Device, label: &str, filter: wgpu::FilterMode) -> wgpu::Sampler {
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some(label),
        mag_filter: filter,
        min_filter: filter,
        ..Default::default()
    })
}

fn dummy_texture(
    device: &wgpu::Device,
    label: &str,
    format: wgpu::TextureFormat,
    sample_count: u32,
) -> wgpu::TextureView {
    // WebGPU requires multisampled textures to be renderable.
    let attachment = if sample_count > 1 {
        wgpu::TextureUsages::RENDER_ATTACHMENT
    } else {
        wgpu::TextureUsages::empty()
    };
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d::default(),
            mip_level_count: 1,
            sample_count,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | attachment,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}
