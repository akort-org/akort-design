//! Background blurs: the canvas behind a glass, blurred in the cells of `exact::lattice` and shown in its outline; and the passes that layer blurs share with them.

use wgpu::BindingResource::TextureView as View;

use super::super::device::PooledTexture;
use super::super::flatten::FlattenedPath;
use super::super::pack::ByteWriter;
use super::super::pipelines::{
    COLOR_FORMAT, ClipPair, Program, Target, bind_group_layout, covering_stencil, depth_stencil,
    storage_type, texture_type, uniform_type,
};
use super::super::replay::path_data;
use super::super::replay_draw::{DrawState, boolean_over_frame, source_canvas_bounds};
use super::super::replay_state::{
    FrameArea, GpuReplaySession, MAX_DRAW_TEXEL_OPS, UploadKind, UploadSlice, strip_areas,
};
use super::super::shaders::{GLASS_WGSL, TURNED_GLASS_WGSL};
use super::LayerStack;
use super::canvas::{Canvas, canvas_area, canvas_behind};
use super::composite::{Inside, draw_into_path};
use super::passes::{
    Region, begin_cleared_pass, begin_load_pass, bind_group, covers_cost, frame_region,
    size_of_texture, upload_uniform, view_of,
};
use super::redrawn::Redrawn;
use super::turned_glass::{
    TURNED_BOUND_BYTES, TURNED_COORD_BYTES, TURNED_TAP_BYTES, TURNED_UNIFORM_BYTES,
    blur_turned_spans,
};
use crate::error::DesignResult;
use crate::raster::display_list::{
    BgBlurSpec, DisplayList, EffectSource, PathData, PathFillRule, ProgressiveBlurSpec,
};
use crate::raster::effects::{
    LEAST_SIGMA, clamp_effect_sigma, is_upright_glass, progressive_blur_px,
};
use crate::raster::exact::lattice::{CanvasAxis, CanvasStep, Lattice, PictureAxis, TurnedAxes};
use crate::raster::exact::{FigmaRounding, PASS_COUNT};

const UNIFORM_BYTES: usize = 32;
const TAP_BYTES: usize = 8;
/// Four numbers, one per pass.
const RECORD_BYTES: usize = 4 * PASS_COUNT;
const STEP_BYTES: usize = 2 * RECORD_BYTES;
/// Per sample of the glass: two steps, four cells and the noise, beside its backdrop.
pub(super) const SHOW_LOADS: u64 = 7;

#[derive(Debug)]
pub struct GlassPipelines {
    blur_layout: wgpu::BindGroupLayout,
    sample: wgpu::RenderPipeline,
    across: wgpu::RenderPipeline,
    down: wgpu::RenderPipeline,
    box_across: wgpu::RenderPipeline,
    box_down: wgpu::RenderPipeline,
    pub(super) turned_layout: wgpu::BindGroupLayout,
    pub(super) turned: wgpu::RenderPipeline,
    show_layout: wgpu::BindGroupLayout,
    /// Inside the stencil.
    show: ClipPair<wgpu::RenderPipeline>,
    /// Over a whole frame without clips.
    show_layer: wgpu::RenderPipeline,
}

impl GlassPipelines {
    pub(in crate::raster::gpu) fn new(device: &wgpu::Device) -> Self {
        let float = wgpu::TextureSampleType::Float { filterable: false };
        let uniform = uniform_type(UNIFORM_BYTES, false);
        let blur_types = [
            uniform,
            storage_type(RECORD_BYTES),
            storage_type(RECORD_BYTES),
            storage_type(TAP_BYTES),
            texture_type(float, true),
            texture_type(float, true),
        ];
        let show_types = [
            uniform,
            storage_type(STEP_BYTES),
            texture_type(float, true),
            texture_type(float, true),
            texture_type(wgpu::TextureSampleType::Uint, false),
        ];
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("glass.wgsl"),
            source: wgpu::ShaderSource::Wgsl(GLASS_WGSL.into()),
        });
        let pipeline_layout = |label, layout: &wgpu::BindGroupLayout| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(layout)],
                immediate_size: 0,
            })
        };
        let blur_layout = bind_group_layout(device, "glass_blur", &blur_types);
        let layout = pipeline_layout("glass_blur", &blur_layout);
        let program = Program::fullscreen(&module, &layout, "vs_fullscreen");
        let cells =
            |label, entry| program.pipeline(device, label, entry, Target::msaa(COLOR_FORMAT));
        let show_layout = bind_group_layout(device, "glass", &show_types);
        let layout = pipeline_layout("glass", &show_layout);
        let program = Program::fullscreen(&module, &layout, "vs_fullscreen");
        let show = ClipPair::new(|depth_compare| {
            let target = Target::msaa(COLOR_FORMAT).depth_stencil(covering_stencil(depth_compare));
            program.pipeline(device, "glass_4x", "fs_glass", target)
        });
        let unclipped = depth_stencil(
            wgpu::CompareFunction::Always,
            false,
            wgpu::StencilState::default(),
        );
        let target = Target::msaa(COLOR_FORMAT).depth_stencil(unclipped);
        let show_layer = program.pipeline(device, "blurred_layer_4x", "fs_layer", target);
        let turned_types = [
            uniform_type(TURNED_UNIFORM_BYTES, false),
            storage_type(TURNED_COORD_BYTES),
            storage_type(TURNED_BOUND_BYTES),
            storage_type(TURNED_TAP_BYTES),
            texture_type(float, true),
        ];
        let turned_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("turned_glass.wgsl"),
            source: wgpu::ShaderSource::Wgsl(TURNED_GLASS_WGSL.into()),
        });
        let turned_layout = bind_group_layout(device, "turned_glass", &turned_types);
        let layout = pipeline_layout("turned_glass", &turned_layout);
        let turned_program = Program::fullscreen(&turned_module, &layout, "vs_fullscreen");
        let turned = turned_program.pipeline(
            device,
            "glass_turned_4x",
            "fs_turned",
            Target::msaa(COLOR_FORMAT),
        );
        Self {
            show_layer,
            sample: cells("glass_sample_4x", "fs_sample"),
            across: cells("glass_across_4x", "fs_across"),
            down: cells("glass_down_4x", "fs_down"),
            box_across: cells("glass_box_across_4x", "fs_box_across"),
            box_down: cells("glass_box_down_4x", "fs_box_down"),
            turned_layout,
            turned,
            blur_layout,
            show_layout,
            show,
        }
    }
}

/// Pixels that a background blur can change if nothing is cropped, which is the box of its path; `None` when it changes nothing.
pub(super) fn glass_region(
    session: &GpuReplaySession<'_>,
    dl: &DisplayList,
    spec: &BgBlurSpec,
    progressive: Option<ProgressiveBlurSpec>,
) -> DesignResult<Option<Region>> {
    let active = match progressive {
        Some(pspec) => progressive_blur_px(session.look.kernel, pspec, session.eff_scale) > 0,
        None => clamp_effect_sigma(spec.radius, session.eff_scale) > LEAST_SIGMA,
    };
    if !active {
        return Ok(None);
    }
    let bounds = source_canvas_bounds(session, dl, &outline_of(spec))?;
    let limit = session.current_frame()?.whole;
    Ok(bounds.and_then(|b| Region::around(b, [0.0; 2], 0, limit)))
}

fn outline_of(spec: &BgBlurSpec) -> EffectSource {
    EffectSource::Path {
        path: spec.path,
        fill_rule: spec.fill_rule,
        transform: spec.transform,
    }
}

/// Shows the blurred canvas behind the current frame inside the path, under the active clips; `below` is the command that starts its node, and it is `in_layer` if it belongs to a layer, open or not.
#[allow(clippy::too_many_arguments)]
pub fn apply_background_blur(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    layers: &LayerStack,
    dl: &DisplayList,
    spec: &BgBlurSpec,
    progressive: Option<ProgressiveBlurSpec>,
    opacity: f32,
    (below, in_layer): (usize, bool),
) -> DesignResult<()> {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.0 {
        return Ok(());
    }
    let Some(whole) = glass_region(session, dl, spec, progressive)? else {
        return Ok(());
    };
    // The plan has every frame hold all that the pixels which matter read, so the others need no blur.
    let Some(held) = canvas_area(session, layers)? else {
        return Ok(());
    };
    let Some(glass) = seen_box(session, draw, dl, spec)? else {
        return Ok(());
    };
    let seen = frame_region(glass, [0; 2]).intersect(held);
    let Some(seen) = seen.map(|seen| session.visible_area(seen.min, seen.max)) else {
        return Ok(());
    };
    let Some(seen) = seen?.map(Region::of) else {
        return Ok(());
    };
    let canvas_ts = session.canvas_ts(spec.transform)?;
    let Some(inside) = Shown::new(session, dl, spec)? else {
        return Ok(());
    };
    if let Some(pspec) = progressive {
        return super::progressive::apply_progressive_bg(
            session,
            draw,
            layers,
            dl,
            spec,
            pspec,
            opacity,
            below,
            (glass, whole, held, seen),
            inside.samples(),
        );
    }

    let origin = session.current_frame()?.origin;
    let radius = f64::from(spec.radius) * f64::from(session.eff_scale);
    let turned_axes = if is_upright_glass(spec.transform) {
        None
    } else {
        let bounds = path_data(dl, spec.path)?.bounds;
        TurnedAxes::from_transform(session.viewport_ts, spec.transform, bounds)
    };
    let [ground, lattice] = match turned_axes {
        Some(turned) => {
            let lat = Lattice::of_turned_glass(session.look.kernel, radius, turned.l1);
            [lat, lat]
        }
        None => {
            let is_straight = spec.is_rect && !in_layer;
            let lattice = Lattice::of_glass(
                session.look.kernel,
                radius,
                is_straight,
                spec.is_in_round_clip,
            );
            let ground = Lattice::of_glass(session.look.kernel, radius, is_straight, false);
            [ground, lattice]
        }
    };
    let lattices = [ground, lattice];
    if let Some(redrawn) = Redrawn::new(
        session,
        layers,
        dl,
        spec,
        lattices,
        turned_axes,
        below,
        (glass, whole),
    )? {
        let (axes, cells, has_holes) = redrawn.blurred(session, lattices, seen)?;
        let steps = axes.each_ref().map(|axis| axis.steps.as_slice());
        return show(
            session,
            inside.samples(),
            seen,
            steps,
            (&cells, has_holes),
            opacity,
        );
    }
    let pad = if turned_axes.is_some_and(|t| t.box_uv.is_some()) {
        3.0 * lattice.cell_texels()
    } else {
        0.0
    };
    let reach_xy = turned_axes.map(|t| t.reach_xy(lattice));
    let axes = [0, 1].map(|axis: usize| {
        let from = f64::from(origin[axis]);
        let on_root = |[low, high]: [i64; 2]| low as i32 + origin[axis]..high as i32 + origin[axis];
        let edges = [glass[axis] + from - pad, glass[axis + 2] + from + pad];
        match reach_xy {
            Some(reach) => CanvasAxis::with_reach(
                lattice,
                axis,
                on_root([seen.min[axis], seen.max[axis]]),
                edges,
                on_root([held.min[axis], held.max[axis]]),
                reach[axis],
            ),
            None => CanvasAxis::new(
                lattice,
                axis,
                on_root([seen.min[axis], seen.max[axis]]),
                edges,
                on_root([held.min[axis], held.max[axis]]),
            ),
        }
    });
    let region = Region {
        min: [0, 1].map(|axis: usize| i64::from(axes[axis].read.start - origin[axis])),
        max: [0, 1].map(|axis: usize| i64::from(axes[axis].read.end - origin[axis])),
    };
    if axes.iter().any(|axis| axis.read.is_empty()) {
        return Ok(());
    }
    let has_uv_box = turned_axes.is_some_and(|t| t.box_uv.is_some());
    let turned = if is_upright_glass(spec.transform) || has_uv_box {
        None
    } else {
        let own_box = PathData::rect(path_data(dl, spec.path)?.bounds);
        let canvas_ts = canvas_ts.cropped_at(region.origin());
        Some(session.flatten_in(&own_box, PathFillRule::NonZero, &canvas_ts, region.size())?)
    };
    let canvas = canvas_behind(session, draw, layers, dl, region, whole, turned)?;
    let corner = [0, 1].map(|axis: usize| region.origin()[axis] + origin[axis]);
    let is_opaque = canvas.is_opaque && !has_uv_box;
    let cells = match turned_axes {
        Some(turned) => {
            let sampled = sample_cells(session, lattice, &axes, &canvas, corner)?;
            drop(canvas);
            blur_turned_spans(
                session,
                lattice,
                [&axes[0].parts, &axes[1].parts],
                sampled,
                &turned,
            )?
        }
        None => {
            let cells = blur_cells(session, lattice, &axes, &canvas, corner)?;
            drop(canvas);
            cells
        }
    };
    let steps = axes.each_ref().map(|axis| axis.steps.as_slice());
    show(
        session,
        inside.samples(),
        seen,
        steps,
        (&cells, is_opaque),
        opacity,
    )
}

/// What a glass shows its blur in.
struct Shown {
    outline: FlattenedPath,
    /// The samples of a Boolean, whose box the outline then is.
    mask: Option<PooledTexture>,
}

impl Shown {
    /// `None` if nothing is covered.
    fn new(
        session: &mut GpuReplaySession<'_>,
        dl: &DisplayList,
        spec: &BgBlurSpec,
    ) -> DesignResult<Option<Self>> {
        let (path, fill_rule, transform) = match spec.cut {
            None | Some(EffectSource::Boolean(_) | EffectSource::SpreadBoolean { .. }) => {
                (spec.path, spec.fill_rule, spec.transform)
            }
            Some(
                EffectSource::Path {
                    path,
                    fill_rule,
                    transform,
                }
                | EffectSource::RoundRect {
                    path,
                    fill_rule,
                    transform,
                    ..
                }
                | EffectSource::SpreadPath {
                    path,
                    fill_rule,
                    transform,
                    ..
                },
            ) => (path, fill_rule, transform),
        };
        let canvas_ts = session.canvas_ts(transform)?;
        let outline = session.flatten(path_data(dl, path)?, fill_rule, &canvas_ts)?;
        let mask = match spec.cut {
            Some(EffectSource::Boolean(id) | EffectSource::SpreadBoolean { own: id, .. }) => {
                match boolean_over_frame(session, dl, id)? {
                    Some(mask) => Some(mask),
                    None => return Ok(None),
                }
            }
            _ => None,
        };
        Ok((!outline.is_empty()).then_some(Self { outline, mask }))
    }

    fn samples(&self) -> Inside<'_> {
        match &self.mask {
            Some(mask) => Inside::Samples(mask, &self.outline),
            None => Inside::Path(&self.outline),
        }
    }
}

/// The box of `outline` in pixels of the current frame, intersected with the boxes of the open clips.
pub(super) fn seen_outline_box(
    session: &GpuReplaySession<'_>,
    draw: &DrawState,
    dl: &DisplayList,
    outline: &EffectSource,
) -> DesignResult<Option<[f64; 4]>> {
    let mut seen = source_canvas_bounds(session, dl, outline)?;
    for clip in draw.open_clips().iter().filter(|clip| !clip.inverted) {
        let (Some([x0, y0, x1, y1]), Some(clip_outline)) = (seen, clip.outline()) else {
            return Ok(None);
        };
        let clip = source_canvas_bounds(session, dl, &clip_outline)?;
        seen = clip.map(|[left, top, right, bottom]| {
            [x0.max(left), y0.max(top), x1.min(right), y1.min(bottom)]
        });
    }
    Ok(seen.filter(|[x0, y0, x1, y1]| x0 < x1 && y0 < y1))
}

/// The box of the glass in pixels of the current frame, as far as the boxes of the open clips leave it: round corners cut neither what is blurred nor how it is weighed.
fn seen_box(
    session: &GpuReplaySession<'_>,
    draw: &DrawState,
    dl: &DisplayList,
    spec: &BgBlurSpec,
) -> DesignResult<Option<[f64; 4]>> {
    seen_outline_box(session, draw, dl, &outline_of(spec))
}

/// One record of four numbers for every column and then for every row.
fn upload_axes<T>(
    session: &mut GpuReplaySession<'_>,
    axes: [&[T]; 2],
    bytes: usize,
    write: impl Fn(&mut ByteWriter, &T) -> DesignResult<()>,
) -> DesignResult<UploadSlice> {
    let kind = UploadKind::Storage;
    let align = session.default_alignment(kind);
    let count = axes[0].len() + axes[1].len();
    session.upload_records(kind, align, count * bytes, |out| {
        let mut records = axes.into_iter().flatten();
        records.try_for_each(|record| write(out, record))
    })
}

/// Samples the canvas into cells without blurring (used before rotated turned-glass passes).
fn sample_cells(
    session: &mut GpuReplaySession<'_>,
    lattice: Lattice,
    axes: &[CanvasAxis; 2],
    canvas: &Canvas,
    corner: [i32; 2],
) -> DesignResult<PooledTexture> {
    let glass = &session.pipes.glass;
    run_canvas_passes(session, lattice, axes, canvas, corner, &[&glass.sample])
}

/// The canvas, whose first pixel is the root texel `corner`, blurred and weighed; every sample is the picture of one pass.
fn blur_cells(
    session: &mut GpuReplaySession<'_>,
    lattice: Lattice,
    axes: &[CanvasAxis; 2],
    canvas: &Canvas,
    corner: [i32; 2],
) -> DesignResult<PooledTexture> {
    let glass = &session.pipes.glass;
    run_canvas_passes(
        session,
        lattice,
        axes,
        canvas,
        corner,
        &[&glass.sample, &glass.across, &glass.down],
    )
}

fn run_canvas_passes(
    session: &mut GpuReplaySession<'_>,
    lattice: Lattice,
    axes: &[CanvasAxis; 2],
    canvas: &Canvas,
    corner: [i32; 2],
    pipelines: &[&wgpu::RenderPipeline],
) -> DesignResult<PooledTexture> {
    let [across, down] = axes;
    let samples = [0, 1].map(|axis: usize| {
        let from = corner[axis];
        let samples = axes[axis].samples.iter();
        let pixels = samples.flat_map(|texels| {
            [0, 1].map(|side: usize| texels.map(|at| at[side].map_or(-1, |at| at - from)))
        });
        pixels.collect::<Vec<_>>()
    });
    let samples = upload_axes(
        session,
        samples.each_ref().map(Vec::as_slice),
        RECORD_BYTES,
        |out, texels| texels.iter().try_for_each(|at| out.write_i32(*at)),
    )?;
    let weights = [&across.weights, &down.weights].map(Vec::as_slice);
    let weights = upload_axes(session, weights, RECORD_BYTES, |out, weights| {
        let mut weights = weights.iter();
        weights.try_for_each(|weight| out.write_f32(*weight as f32))
    })?;
    CellPasses {
        size: [across, down].map(|axis| axis.samples.len() as u32),
        samples: Some(&samples),
        weights: &weights,
        is_opaque: canvas.is_opaque,
        beyond: None,
    }
    .run(session, lattice, canvas.samples.clone(), pipelines)
}

/// Blurs the finished cells of pictures; all weigh the same, or as much as their alpha if they are else opaque.
pub(super) fn blur_picture(
    session: &mut GpuReplaySession<'_>,
    lattice: Lattice,
    cells: PooledTexture,
    is_opaque: bool,
) -> DesignResult<PooledTexture> {
    let size = size_of_texture(&cells);
    let ones = size.map(|side| vec![[1.0_f32; PASS_COUNT]; side as usize]);
    let ones = ones.each_ref().map(Vec::as_slice);
    let weights = upload_axes(session, ones, RECORD_BYTES, |out, ones| {
        ones.iter().try_for_each(|one| out.write_f32(*one))
    })?;
    let glass = &session.pipes.glass;
    CellPasses {
        size,
        samples: None,
        weights: &weights,
        is_opaque,
        beyond: None,
    }
    .run(session, lattice, cells, &[&glass.across, &glass.down])
}

/// Blurs the cells of a picture of which the box of a glass leaves whole ones: `places` says how the columns and the rows lie to it, and the first ones beside it hold what is in `beyond`, or nothing.
pub(super) fn blur_boxed(
    session: &mut GpuReplaySession<'_>,
    lattice: Lattice,
    cells: PooledTexture,
    beyond: Option<&PooledTexture>,
    places: &[Vec<[i32; PASS_COUNT]>; 2],
) -> DesignResult<PooledTexture> {
    let places = places.each_ref().map(Vec::as_slice);
    let weights = upload_axes(session, places, RECORD_BYTES, |out, places| {
        let mut places = places.iter();
        places.try_for_each(|place| out.write_f32(*place as f32))
    })?;
    let glass = &session.pipes.glass;
    CellPasses {
        size: size_of_texture(&cells),
        samples: None,
        weights: &weights,
        is_opaque: false,
        beyond,
    }
    .run(
        session,
        lattice,
        cells,
        &[&glass.box_across, &glass.box_down],
    )
}

/// What the passes over the cells read beside their source.
struct CellPasses<'c> {
    size: [u32; 2],
    /// For the pass that samples a canvas.
    samples: Option<&'c UploadSlice>,
    weights: &'c UploadSlice,
    is_opaque: bool,
    /// What the cells beside the box of a glass hold.
    beyond: Option<&'c PooledTexture>,
}

impl CellPasses<'_> {
    fn run(
        self,
        session: &mut GpuReplaySession<'_>,
        lattice: Lattice,
        mut source: PooledTexture,
        pipelines: &[&wgpu::RenderPipeline],
    ) -> DesignResult<PooledTexture> {
        let tent = lattice.tent();
        // The middle cell first, then a tap for each two cells beside it.
        let taps = std::iter::once((tent.middle, 0));
        let taps = taps.chain(tent.taps.iter().map(|tap| (tap.weight, tap.share)));
        let kind = UploadKind::Storage;
        let align = session.default_alignment(kind);
        let pairs = tent.taps.len() as u32;
        let bytes = (pairs as usize + 1) * TAP_BYTES;
        let tent = session.upload_records(kind, align, bytes, |out| {
            let mut taps = taps.clone();
            taps.try_for_each(|(weight, share)| {
                out.write_f32(weight as f32)?;
                out.write_u32(share)
            })
        })?;

        let size = self.size;
        let is_export = session.rounding == FigmaRounding::Export;
        let pipes = session.pipes;
        let samples = match self.samples {
            Some(samples) => samples.binding(),
            None => pipes.dummies.dummy_storage.as_entire_binding(),
        };
        let beyond = self
            .beyond
            .map_or_else(|| pipes.dummies.dummy_msaa_4x_rgba.clone(), view_of);
        for pipeline in pipelines {
            let is_sampling = std::ptr::eq(*pipeline, &pipes.glass.sample);
            let loads = if is_sampling {
                1
            } else {
                u64::from(4 * pairs + 1)
            };
            let uniform = upload_uniform(session, UNIFORM_BYTES, |out| {
                let has_beyond = u32::from(self.beyond.is_some());
                out.write_vec4_u32([size[0], size[1], pairs, 0])?;
                out.write_vec4_u32([
                    u32::from(self.is_opaque),
                    u32::from(is_export),
                    has_beyond,
                    0,
                ])
            })?;
            let target = session.acquire_frame_color(size)?;
            let target_view = view_of(&target);
            let from = view_of(&source);
            let inputs = [
                uniform.binding(),
                samples.clone(),
                self.weights.binding(),
                tent.binding(),
                View(&from),
                View(&beyond),
            ];
            let inputs = bind_group(session, &pipes.glass.blur_layout, &inputs);
            let ops_per_row = covers_cost(1, loads, [size[0], 1]).texels;
            let label = if is_sampling {
                "blur-sample"
            } else if std::ptr::eq(*pipeline, &pipes.glass.across)
                || std::ptr::eq(*pipeline, &pipes.glass.box_across)
            {
                "blur-h"
            } else {
                "blur-v"
            };
            let clear = wgpu::Color::TRANSPARENT;
            for (idx, strip) in
                strip_areas(FrameArea::full(size), ops_per_row, MAX_DRAW_TEXEL_OPS, 1).enumerate()
            {
                session.charge(covers_cost(1, loads, strip.size()))?;
                let mut pass = if idx == 0 {
                    begin_cleared_pass(&mut session.encoder, label, &target_view, clear)
                } else {
                    begin_load_pass(&mut session.encoder, label, &target_view)
                };
                let ([x, y], [w, h]) = (strip.min, strip.size());
                pass.set_scissor_rect(x, y, w, h);
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &inputs, &[]);
                pass.draw(0..3, 0..1);
                drop(pass);
            }
            drop(target_view);
            source = target;
        }
        Ok(source)
    }
}

/// Fades the samples of `seen` that are `inside` towards the blurred cells.
pub(super) fn show(
    session: &mut GpuReplaySession<'_>,
    inside: Inside<'_>,
    seen: Region,
    steps: [&[CanvasStep]; 2],
    (cells, is_opaque): (&PooledTexture, bool),
    opacity: f32,
) -> DesignResult<()> {
    let (uniform, steps) = upload_show(session, seen, steps, is_opaque, opacity)?;
    let glass = &session.pipes.glass;
    draw_into_path(
        session,
        inside,
        seen,
        (SHOW_LOADS, SHOW_LOADS),
        &glass.show,
        |session, backdrop| bind_show(session, [&uniform, &steps], cells, backdrop),
    )
}

/// Draws blurred cells over `seen` of the current frame, which is empty and has no clips.
pub(super) fn show_layer(
    session: &mut GpuReplaySession<'_>,
    seen: FrameArea,
    axes: &[PictureAxis; 2],
    cells: &PooledTexture,
) -> DesignResult<()> {
    let steps = axes.each_ref().map(|axis| axis.steps.as_slice());
    let (uniform, steps) = upload_show(session, Region::of(seen), steps, false, 1.0)?;
    let blank = &session.pipes.dummies.dummy_msaa_4x_rgba;
    let inputs = bind_show(session, [&uniform, &steps], cells, blank);
    let ops_per_row = covers_cost(1, SHOW_LOADS, [seen.size()[0], 1]).texels;
    for strip in strip_areas(seen, ops_per_row, MAX_DRAW_TEXEL_OPS, 1) {
        session.charge(covers_cost(1, SHOW_LOADS, strip.size()))?;
        let pipes = session.pipes;
        let pass = session.frame_pass(strip)?;
        pass.set_pipeline(&pipes.glass.show_layer);
        pass.set_bind_group(0, &inputs, &[]);
        pass.draw(0..3, 0..1);
    }
    Ok(())
}

fn bind_show(
    session: &GpuReplaySession<'_>,
    [uniform, steps]: [&UploadSlice; 2],
    cells: &PooledTexture,
    backdrop: &wgpu::TextureView,
) -> wgpu::BindGroup {
    let cells = view_of(cells);
    let inputs = [
        uniform.binding(),
        steps.binding(),
        View(&cells),
        View(backdrop),
        session.ctx.noise.binding(session.look.dither),
    ];
    bind_group(session, &session.pipes.glass.show_layout, &inputs)
}

/// The uniform and the steps of the columns and rows of `seen`, which show cells.
fn upload_show(
    session: &mut GpuReplaySession<'_>,
    seen: Region,
    steps: [&[CanvasStep]; 2],
    is_opaque: bool,
    opacity: f32,
) -> DesignResult<(UploadSlice, UploadSlice)> {
    let origin = session.current_frame()?.origin;
    let is_export = session.rounding == FigmaRounding::Export;
    let columns = steps[0].len() as u32;
    let steps = upload_axes(session, steps, STEP_BYTES, |out, step| {
        out.write_vec4_u32(step.shares)?;
        out.write_vec4_u32([step.low, 0, 0, 0])
    })?;
    let first = seen.origin();
    let uniform = upload_uniform(session, UNIFORM_BYTES, |out| {
        let first = [0, 1].map(|axis: usize| first[axis] + origin[axis]);
        for value in origin.into_iter().chain(first) {
            out.write_i32(value)?;
        }
        out.write_u32(columns)?;
        out.write_f32(opacity)?;
        out.write_u32(u32::from(is_opaque))?;
        out.write_u32(u32::from(is_export))
    })?;
    Ok((uniform, steps))
}
