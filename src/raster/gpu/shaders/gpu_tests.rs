use std::ops::Range;

use futures_executor::block_on;
use wgpu::{BindingResource, BufferUsages, Color, RenderPipeline, Texture, TextureFormat};

use super::super::device::GpuContext;
use super::super::pack::{
    BlurUniform, ByteWriter, CompositeUniform, MorphUniform, PAINT_BLEND_SHIFT, PAINT_FLAG_MASK,
    PAINT_KIND_SOLID, PaintUniform, PosVertex, Stop, blend_mode_id,
};
use super::super::pipelines::{
    COLOR_FORMAT, COVERAGE_FORMAT, DEPTH_STENCIL_FORMAT, GpuPipelines, MSAA_SAMPLES,
    WINDING_CARRY_FORMAT, WINDING_FORMAT, paint_uniform_binding, paint_uniform_stride,
};
use super::super::readback::{gpu_or_skip, readback_texture_rgba_blocking};
use super::*;
use crate::error::DesignResult;
use crate::ir::{BlendMode, ImageFilters, Transform2D};
use crate::limits::RequestMemoryBudget;

const MODULES: [(&str, &str); 7] = [
    ("stencil.wgsl", STENCIL_WGSL),
    ("paint.wgsl", PAINT_WGSL),
    ("blend.wgsl", BLEND_WGSL),
    ("blur.wgsl", BLUR_WGSL),
    ("morph.wgsl", MORPH_WGSL),
    ("composite.wgsl", COMPOSITE_WGSL),
    ("resolve.wgsl", RESOLVE_WGSL),
];

const SIZE: u32 = 16;
const MIB: usize = 1024 * 1024;
const CLEAR: [u8; 4] = [0; 4];
const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];

/// Rectangles in the shared vertex buffer; swapped x bounds reverse the orientation.
const RECTS: [[f32; 4]; 6] = [
    [0.0, 0.0, 16.0, 16.0],
    [2.0, 2.0, 14.0, 14.0],
    [14.0, 2.0, 2.0, 14.0],
    [6.0, 6.0, 10.0, 10.0],
    [10.0, 6.0, 6.0, 10.0],
    [0.0, 0.0, 8.0, 16.0],
];
const FULL: u32 = 0;
const BIG: u32 = 1;
const BIG_REVERSED: u32 = 2;
const SMALL: u32 = 3;
const SMALL_REVERSED: u32 = 4;
const LEFT: u32 = 5;

/// Records in the shared uniform buffer, selected through the dynamic offset.
const PAINT_RED: u32 = 0;
const PAINT_GREEN: u32 = 1;
const PAINT_WHITE: u32 = 2;
const PAINT_MULTIPLY: u32 = 3;
const PAINT_MULTIPLY_MASK: u32 = 4;

/// Bind group families for `Draws::post`.
const BLUR: usize = 0;
const MORPH: usize = 1;
const COMPOSITE: usize = 2;

fn paints() -> [PaintUniform; 5] {
    let solid = |color, flags| PaintUniform {
        color,
        inv_ts: Transform2D::default(),
        paint_ts: Transform2D::default(),
        node_size: [SIZE as f32; 2],
        opacity: 1.0,
        paint_kind: PAINT_KIND_SOLID,
        stop_start: 0,
        stop_count: 0,
        flags,
        image_size: [1.0; 2],
        viewport_size: [SIZE as f32; 2],
        filters: ImageFilters::default(),
    };
    let multiply = blend_mode_id(BlendMode::Multiply) << PAINT_BLEND_SHIFT;
    [
        solid([1.0, 0.0, 0.0, 1.0], 0),
        solid([0.0, 1.0, 0.0, 1.0], 0),
        solid([1.0; 4], 0),
        solid([1.0, 0.6, 0.2, 1.0], multiply),
        solid([1.0, 0.6, 0.2, 1.0], multiply | PAINT_FLAG_MASK),
    ]
}

fn packed(write: impl FnOnce(&mut ByteWriter) -> DesignResult<()>) -> Vec<u8> {
    let mut out = ByteWriter::new(&RequestMemoryBudget::new(MIB)).unwrap();
    write(&mut out).unwrap();
    assert_eq!(out.sanitized_count(), 0);
    out.into_parts().0
}

/// Runs `work` inside error scopes for every error class and returns what they caught.
fn captured<T>(ctx: &GpuContext, work: impl FnOnce() -> T) -> (T, Vec<String>) {
    let scopes = [
        wgpu::ErrorFilter::OutOfMemory,
        wgpu::ErrorFilter::Internal,
        wgpu::ErrorFilter::Validation,
    ]
    .map(|filter| ctx.device.push_error_scope(filter));
    let value = work();
    let errors = scopes
        .into_iter()
        .rev()
        .filter_map(|scope| block_on(scope.pop()))
        .map(|error| error.to_string())
        .collect();
    (value, errors)
}

fn checked<T>(ctx: &GpuContext, what: &str, work: impl FnOnce() -> T) -> T {
    let (value, errors) = captured(ctx, work);
    assert!(errors.is_empty(), "{what}: {errors:#?}");
    value
}

fn hardware_or_skip(test: &str) -> Option<GpuContext> {
    let ctx = gpu_or_skip(test)?;
    let info = &ctx.adapter_info;
    eprintln!("{test}: adapter `{}` ({:?})", info.name, info.backend);
    let required = std::env::var("AKORT_REQUIRE_GPU").is_ok_and(|value| value == "1");
    assert!(
        !(required && ctx.is_software_adapter()),
        "AKORT_REQUIRE_GPU=1 but only the software adapter `{}` is available",
        info.name
    );
    Some(ctx)
}

fn assert_healthy(ctx: &GpuContext) {
    ctx.device
        .poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(std::time::Duration::from_secs(10)),
        })
        .unwrap();
    assert_eq!(ctx.first_uncaptured_error(), None);
    assert_eq!(ctx.device_lost_reason(), None);
}

/// Overrides for one pass; everything left out is bound to the pipelines' fallback resources.
enum Input<'a> {
    Winding(&'a Texture),
    Accum(&'a Texture),
    TexA(&'a Texture),
    TexB(&'a Texture),
    Msaa(&'a Texture),
    Delta(&'a Texture),
    Flags(u32),
    Clear(Color),
}
use Input::*;

struct Rig {
    ctx: GpuContext,
    pipes: GpuPipelines,
    stride: u32,
    vertices: wgpu::Buffer,
    paints: wgpu::Buffer,
    unit_weight: wgpu::Buffer,
}

impl Rig {
    fn new(test: &str) -> Option<Self> {
        let ctx = hardware_or_skip(test)?;
        let pipes = checked(&ctx, "pipelines", || GpuPipelines::new(&ctx.device));
        let stride = paint_uniform_stride(&ctx.limits);
        let vertices = packed(|out| {
            RECTS.iter().try_for_each(|&[x0, y0, x1, y1]| {
                [[x0, y0], [x1, y0], [x1, y1], [x0, y0], [x1, y1], [x0, y1]]
                    .into_iter()
                    .try_for_each(|pos| PosVertex { pos }.write(out))
            })
        });
        let paints = packed(|out| {
            paints().iter().try_for_each(|paint| {
                paint.write(out)?;
                out.pad_to(stride as usize)
            })
        });
        Some(Self {
            stride,
            vertices: buffer(&ctx, BufferUsages::VERTEX, &vertices),
            paints: buffer(&ctx, BufferUsages::UNIFORM, &paints),
            unit_weight: buffer(&ctx, BufferUsages::STORAGE, &1.0_f32.to_le_bytes()),
            pipes,
            ctx,
        })
    }

    /// Draws into a fresh `SIZE`x`SIZE` target; 4x color and coverage targets get depth-stencil.
    fn pass(
        &self,
        format: TextureFormat,
        samples: u32,
        inputs: &[Input<'_>],
        draw: impl FnOnce(&mut Draws<'_>),
    ) -> Texture {
        checked(&self.ctx, "pass", || {
            let target = self.target(format, samples);
            let depth = (samples == MSAA_SAMPLES
                && [COLOR_FORMAT, COVERAGE_FORMAT].contains(&format))
            .then(|| {
                self.target(DEPTH_STENCIL_FORMAT, samples)
                    .create_view(&Default::default())
            });
            let groups = self.groups(inputs);
            let clear = inputs.iter().find_map(|input| match input {
                Clear(color) => Some(*color),
                _ => None,
            });
            let mut encoder = self.ctx.device.create_command_encoder(&Default::default());
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.create_view(&Default::default()),
                    depth_slice: None,
                    resolve_target: None,
                    ops: cleared(clear.unwrap_or_default()),
                })],
                depth_stencil_attachment: depth.as_ref().map(|view| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: Some(cleared(0.0)),
                        stencil_ops: Some(cleared(0)),
                    }
                }),
                ..Default::default()
            });
            let mut draws = Draws {
                rig: self,
                groups,
                pass,
            };
            draws.pass.set_vertex_buffer(0, self.vertices.slice(..));
            draw(&mut draws);
            drop(draws);
            self.ctx.queue.submit([encoder.finish()]);
            target
        })
    }

    fn color(&self, inputs: &[Input<'_>], draw: impl FnOnce(&mut Draws<'_>)) -> Pixels {
        let msaa = self.pass(COLOR_FORMAT, MSAA_SAMPLES, inputs, draw);
        let resolved = self.resolve(&self.pipes.resolve_msaa_rgba_1x, COLOR_FORMAT, &msaa);
        self.read(&resolved)
    }

    fn resolve(&self, with: &RenderPipeline, format: TextureFormat, msaa: &Texture) -> Texture {
        self.pass(format, 1, &[Msaa(msaa)], |draws| {
            draws.post(COMPOSITE, with)
        })
    }

    fn solid(&self, samples: u32, [r, g, b, a]: [f64; 4]) -> Texture {
        let clear = Clear(Color { r, g, b, a });
        self.pass(COLOR_FORMAT, samples, &[clear], |_| {})
    }

    /// Accumulates the signed winding of `(shape, turns)` fans in `R16Float`.
    fn winding(&self, fans: &[(u32, u32)]) -> Texture {
        self.pass(WINDING_FORMAT, MSAA_SAMPLES, &[], |draws| {
            for &(shape, turns) in fans {
                draws.fan(&self.pipes.high_winding_r16f_4x, shape, turns);
            }
        })
    }

    /// Folds one chunk per `(shape, turns)` fan into an `Rg16Float` total.
    fn carried_winding(&self, chunks: &[(u32, u32)]) -> Texture {
        let carry = &self.pipes.high_winding_carry_rg16f_4x;
        let mut total: Option<Texture> = None;
        for &fan in chunks {
            let chunk = self.winding(&[fan]);
            let mut inputs = vec![Winding(&chunk)];
            inputs.extend(total.as_ref().map(Accum));
            let next = self.pass(WINDING_CARRY_FORMAT, MSAA_SAMPLES, &inputs, |draws| {
                draws.mark(carry);
            });
            total = Some(next);
        }
        total.unwrap()
    }

    fn read(&self, texture: &Texture) -> Pixels {
        let budget = RequestMemoryBudget::new(MIB);
        let vram = self.ctx.vram_budget();
        readback_texture_rgba_blocking(&self.ctx, vram, &budget, texture, SIZE, SIZE, false)
            .map(|(bytes, _)| Pixels(bytes))
            .unwrap()
    }

    fn target(&self, format: TextureFormat, sample_count: u32) -> Texture {
        let size = wgpu::Extent3d {
            width: SIZE,
            height: SIZE,
            ..Default::default()
        };
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC;
        self.ctx.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
    }

    fn groups(&self, inputs: &[Input<'_>]) -> Groups {
        let dummies = &self.pipes.dummies;
        let mut winding = dummies.dummy_msaa_4x_r16f.clone();
        let mut accum = dummies.dummy_msaa_4x_rg16f.clone();
        let mut tex_a = dummies.dummy_rgba_1x.clone();
        let mut tex_b = dummies.dummy_r8_1x.clone();
        let mut msaa = dummies.dummy_msaa_4x_rgba.clone();
        let mut delta = dummies.dummy_rgba16sint_1x.clone();
        let mut flags = 0;
        for input in inputs {
            let (slot, texture) = match input {
                Winding(texture) => (&mut winding, texture),
                Accum(texture) => (&mut accum, texture),
                TexA(texture) => (&mut tex_a, texture),
                TexB(texture) => (&mut tex_b, texture),
                Msaa(texture) => (&mut msaa, texture),
                Delta(texture) => (&mut delta, texture),
                Flags(bits) => {
                    flags = *bits;
                    continue;
                }
                Clear(_) => continue,
            };
            *slot = texture.create_view(&Default::default());
        }
        let [winding, accum, tex_a, tex_b, msaa, delta] =
            [&winding, &accum, &tex_a, &tex_b, &msaa, &delta].map(BindingResource::TextureView);
        let nearest = BindingResource::Sampler(&self.pipes.nearest_clamp_sampler);
        let linear = BindingResource::Sampler(&self.pipes.linear_clamp_sampler);

        let uniform = |bytes: Vec<u8>| buffer(&self.ctx, BufferUsages::UNIFORM, &bytes);
        let extent = SIZE as f32;
        // Horizontal, radius 0, scale 1; BlurUniform and MorphUniform share this layout.
        let kernel = uniform(packed(|out| {
            out.write_vec4_u32([1, 0, 0, 0])?;
            out.write_vec4_f32([extent, extent, 1.0, 1.0])
        }));
        let composite = CompositeUniform {
            color: [1.0, 0.0, 0.0, 1.0],
            opacity: 1.0,
            offset: [0.0; 2],
            src_size: [extent; 2],
            dst_size: [extent; 2],
            mode: 0,
            blend_mode: BlendMode::Normal,
            flags,
        };
        let composite = uniform(packed(|out| composite.write(out)));

        let stops = &dummies.dummy_storage;
        let [kernel, composite, weight, stops] =
            [&kernel, &composite, &self.unit_weight, stops].map(|b| b.as_entire_binding());
        let layouts = &self.pipes.layouts;
        let bind = |layout, resources: &[BindingResource<'_>]| bind(&self.ctx, layout, resources);
        let paint = || paint_uniform_binding(&self.paints);
        Groups {
            stencil: bind(&layouts.stencil_bg0_bgl, &[paint()]),
            winding: bind(&layouts.stencil_bg1_winding_bgl, &[winding.clone(), accum]),
            paint: bind(&layouts.paint_bg0_bgl, &[paint(), stops]),
            paint_inputs: bind(
                &layouts.paint_bg1_bgl,
                &[tex_a.clone(), nearest, tex_b.clone(), winding],
            ),
            backdrop: bind(&layouts.blend_bg2_bgl, &[msaa.clone(), tex_b.clone()]),
            post: [
                [
                    bind(&layouts.blur_bg0_bgl, &[kernel.clone(), weight]),
                    bind(
                        &layouts.blur_bg1_bgl,
                        &[tex_a.clone(), tex_b.clone(), delta, linear.clone()],
                    ),
                ],
                [
                    bind(&layouts.morph_bg0_bgl, &[kernel]),
                    bind(&layouts.morph_bg1_bgl, std::slice::from_ref(&tex_a)),
                ],
                [
                    bind(&layouts.composite_bg0_bgl, &[composite]),
                    bind(&layouts.composite_bg1_bgl, &[tex_a, tex_b, msaa, linear]),
                ],
            ],
        }
    }
}

/// Runs `body` on the adapter, then checks that the device reported nothing afterwards.
fn on_gpu(test: &str, body: impl FnOnce(&Rig, &GpuPipelines)) {
    if let Some(rig) = Rig::new(test) {
        body(&rig, &rig.pipes);
        assert_healthy(&rig.ctx);
    }
}

struct Groups {
    stencil: wgpu::BindGroup,
    winding: wgpu::BindGroup,
    paint: wgpu::BindGroup,
    paint_inputs: wgpu::BindGroup,
    backdrop: wgpu::BindGroup,
    /// Indexed by `BLUR`, `MORPH` and `COMPOSITE`.
    post: [[wgpu::BindGroup; 2]; 3],
}

struct Draws<'a> {
    rig: &'a Rig,
    groups: Groups,
    pass: wgpu::RenderPass<'a>,
}

impl Draws<'_> {
    /// Draws `turns` coincident copies of one rectangle's triangles.
    fn fan(&mut self, pipeline: &RenderPipeline, shape: u32, turns: u32) {
        self.pass.set_pipeline(pipeline);
        self.pass.set_bind_group(0, &self.groups.stencil, &[0]);
        self.pass.draw(rect(shape), 0..turns);
    }

    /// Draws a fullscreen clip mark, winding carry or stencil conversion.
    fn mark(&mut self, pipeline: &RenderPipeline) {
        self.pass.set_pipeline(pipeline);
        self.pass.set_bind_group(0, &self.groups.stencil, &[0]);
        self.pass.set_bind_group(1, &self.groups.winding, &[]);
        self.pass.draw(0..3, 0..1);
    }

    /// Covers the whole target with one paint record.
    fn cover(&mut self, pipeline: &RenderPipeline, paint: u32) {
        self.pass.set_pipeline(pipeline);
        let offset = paint * self.rig.stride;
        self.pass.set_bind_group(0, &self.groups.paint, &[offset]);
        self.pass.set_bind_group(1, &self.groups.paint_inputs, &[]);
        self.pass.set_bind_group(2, &self.groups.backdrop, &[]);
        self.pass.draw(rect(FULL), 0..1);
    }

    /// Runs a fullscreen blur, morph or composite pass.
    fn post(&mut self, family: usize, pipeline: &RenderPipeline) {
        self.pass.set_pipeline(pipeline);
        let [uniforms, textures] = &self.groups.post[family];
        self.pass.set_bind_group(0, uniforms, &[]);
        self.pass.set_bind_group(1, textures, &[]);
        self.pass.draw(0..3, 0..1);
    }
}

fn cleared<V>(value: V) -> wgpu::Operations<V> {
    wgpu::Operations {
        load: wgpu::LoadOp::Clear(value),
        store: wgpu::StoreOp::Store,
    }
}

fn rect(shape: u32) -> Range<u32> {
    shape * 6..(shape + 1) * 6
}

fn buffer(ctx: &GpuContext, usage: BufferUsages, bytes: &[u8]) -> wgpu::Buffer {
    let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: bytes.len() as u64,
        usage: usage | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    ctx.queue.write_buffer(&buffer, 0, bytes);
    buffer
}

fn bind(
    ctx: &GpuContext,
    layout: &wgpu::BindGroupLayout,
    resources: &[BindingResource<'_>],
) -> wgpu::BindGroup {
    let entries: Vec<_> = (0..)
        .zip(resources)
        .map(|(binding, resource)| wgpu::BindGroupEntry {
            binding,
            resource: resource.clone(),
        })
        .collect();
    ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout,
        entries: &entries,
    })
}

#[derive(Debug, PartialEq)]
struct Pixels(Vec<u8>);

impl Pixels {
    fn at(&self, x: u32, y: u32) -> [u8; 4] {
        let start = ((y * SIZE + x) * 4) as usize;
        self.0[start..start + 4].try_into().unwrap()
    }

    /// Pixels outside BIG, in its left and right halves, and inside SMALL.
    fn probes(&self) -> [[u8; 4]; 4] {
        [(0, 0), (3, 8), (12, 8), (8, 8)].map(|(x, y)| self.at(x, y))
    }
}

fn compile(ctx: &GpuContext, label: &str, source: &str) -> (wgpu::ShaderModule, Vec<String>) {
    let (module, scoped) = captured(ctx, || {
        ctx.device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            })
    });
    let info = block_on(module.get_compilation_info());
    let messages = info.messages.iter().map(|m| format!("{label}: {m:?}"));
    let messages = messages.chain(scoped).collect();
    (module, messages)
}

#[test]
fn every_module_compiles_without_diagnostics() {
    let Some(ctx) = hardware_or_skip("every_module_compiles") else {
        return;
    };
    let (_, control) = compile(&ctx, "control.wgsl", "fn broken() {\n missing(); }");
    assert!(control[0].contains("line_number: 2"), "{control:#?}");

    let messages: Vec<String> = MODULES
        .iter()
        .flat_map(|(label, source)| compile(&ctx, label, source).1)
        .collect();
    assert!(messages.is_empty(), "{messages:#?}");
    assert_healthy(&ctx);
}

/// Copies `;`-separated vec4 fields to a storage buffer, exposing their WGSL offsets as bytes.
fn probe_abi(ctx: &GpuContext, source: &str, fields: &str, inputs: &[&wgpu::Buffer]) -> Vec<u8> {
    let fields: Vec<&str> = fields.split(';').collect();
    let writes: String = (0..)
        .zip(&fields)
        .map(|(i, field)| format!("    probe_out[{i}] = bitcast<vec4<u32>>({field});\n"))
        .collect();
    let source = format!(
        "{source}\n@group(0) @binding({})\n\
         var<storage, read_write> probe_out: array<vec4<u32>>;\n\
         @compute @workgroup_size(1)\nfn cs_probe() {{\n{writes}}}\n",
        inputs.len()
    );
    let (module, messages) = compile(ctx, "probe", &source);
    assert!(messages.is_empty(), "{messages:#?}");
    let zeros = vec![0; fields.len() * 16];
    let out_usage = BufferUsages::STORAGE | BufferUsages::COPY_SRC;
    let out = buffer(ctx, out_usage, &zeros);
    let staging = buffer(ctx, BufferUsages::MAP_READ, &zeros);
    checked(ctx, "ABI probe", || {
        let device = &ctx.device;
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: None,
            layout: None,
            module: &module,
            entry_point: Some("cs_probe"),
            compilation_options: Default::default(),
            cache: None,
        });
        let resources: Vec<_> = inputs
            .iter()
            .chain([&&out])
            .map(|buffer| buffer.as_entire_binding())
            .collect();
        let group = bind(ctx, &pipeline.get_bind_group_layout(0), &resources);
        let mut encoder = device.create_command_encoder(&Default::default());
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(1, 1, 1);
        drop(pass);
        encoder.copy_buffer_to_buffer(&out, 0, &staging, 0, out.size());
        ctx.queue.submit([encoder.finish()]);
        let mapped = |result: Result<(), wgpu::BufferAsyncError>| result.unwrap();
        staging.slice(..).map_async(wgpu::MapMode::Read, mapped);
    });
    assert_healthy(ctx);
    staging.slice(..).get_mapped_range().unwrap().to_vec()
}

#[test]
fn wgsl_struct_offsets_and_strides_match_the_packed_bytes() {
    let Some(ctx) = hardware_or_skip("wgsl_struct_offsets") else {
        return;
    };
    let pattern = |size: usize, base: usize| -> Vec<u8> {
        (0..size / 4)
            .flat_map(|word| ((base + word) as f32).to_le_bytes())
            .collect()
    };
    let count = |n: u32| [n, 0, 0, 0].map(u32::to_le_bytes).concat();
    let uniform = |bytes: &[u8]| buffer(&ctx, BufferUsages::UNIFORM, bytes);
    let storage = |bytes: &[u8]| buffer(&ctx, BufferUsages::STORAGE, bytes);

    assert_eq!((PaintUniform::SIZE, Stop::SIZE), (160, 32));
    let paint = pattern(PaintUniform::SIZE, 1);
    let stops = pattern(Stop::SIZE * 3, 1000);
    let (paint_buffer, stops_buffer) = (uniform(&paint), storage(&stops));
    let paint_fields = "u.color; u.inv_ts_row0; u.inv_ts_row1; u.paint_ts_row0; \
         u.paint_ts_row1; u.node_params; u.kind_params; u.size_params; u.filters0; u.filters1";
    let stop_fields = "stops[0].color; stops[0].pos_and_pad; stops[1].color; \
         stops[1].pos_and_pad; stops[2].color; stops[2].pos_and_pad; \
         vec4<u32>(arrayLength(&stops), 0u, 0u, 0u)";
    let bytes = probe_abi(&ctx, STENCIL_WGSL, paint_fields, &[&paint_buffer]);
    assert_eq!(bytes, paint);
    for source in [PAINT_WGSL, BLEND_WGSL] {
        let fields = format!("{paint_fields}; {stop_fields}");
        let bytes = probe_abi(&ctx, source, &fields, &[&paint_buffer, &stops_buffer]);
        assert_eq!(bytes, [&paint[..], &stops, &count(3)].concat());
    }

    let blur = pattern(BlurUniform::SIZE, 1);
    let weights = storage(&pattern(20, 2000));
    let fields = "u.params; u.size; vec4<f32>(weights[0], weights[1], weights[2], weights[3]); \
         vec4<u32>(arrayLength(&weights), 0u, 0u, 0u)";
    let bytes = probe_abi(&ctx, BLUR_WGSL, fields, &[&uniform(&blur), &weights]);
    assert_eq!(bytes, [blur, pattern(16, 2000), count(5)].concat());

    let morph = pattern(MorphUniform::SIZE, 1);
    let bytes = probe_abi(&ctx, MORPH_WGSL, "u.params; u.size", &[&uniform(&morph)]);
    assert_eq!(bytes, morph);

    let composite = pattern(CompositeUniform::SIZE, 1);
    let fields = "u.color; u.params; u.size; u.modes";
    let bytes = probe_abi(&ctx, COMPOSITE_WGSL, fields, &[&uniform(&composite)]);
    assert_eq!(bytes, composite);
}

mod passes;
