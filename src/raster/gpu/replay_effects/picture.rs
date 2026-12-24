//! Draws something once more in the pictures of `exact::lattice`, which Figma blurs: a layer with its blur, and what else is not simply on the canvas.

use std::ops::Range;

use wgpu::BindingResource::TextureView as View;

use super::super::device::PooledTexture;
use super::super::pipelines::{
    COLOR_FORMAT, Program, Target, bind_group_layout, texture_type, uniform_type,
};
use super::super::replay_state::GpuReplaySession;
use super::super::shaders::PICTURE_WGSL;
use super::glass::{blur_picture, show_layer};
use super::passes::{Region, begin_cleared_pass, bind_group, covers_cost, upload_uniform, view_of};
use crate::error::DesignResult;
use crate::ir::{FigmaRounding, Transform2D};
use crate::raster::exact::PASS_COUNT;
use crate::raster::exact::lattice::{Lattice, PictureAxis, PicturePart};

const UNIFORM_BYTES: usize = 48;

#[derive(Debug)]
pub struct PicturePipelines {
    layout: wgpu::BindGroupLayout,
    reduce: wgpu::RenderPipeline,
}

impl PicturePipelines {
    pub(in crate::raster::gpu) fn new(device: &wgpu::Device) -> Self {
        let float = wgpu::TextureSampleType::Float { filterable: false };
        let types = [
            uniform_type(UNIFORM_BYTES, false),
            texture_type(float, true),
            texture_type(float, true),
        ];
        let layout = bind_group_layout(device, "picture", &types);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("picture.wgsl"),
            source: wgpu::ShaderSource::Wgsl(PICTURE_WGSL.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("picture"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let program = Program::fullscreen(&module, &pipeline_layout, "vs_fullscreen");
        let target = Target::msaa(COLOR_FORMAT);
        let reduce = program.pipeline(device, "picture_reduce_4x", "fs_reduce", target);
        Self { layout, reduce }
    }
}

/// How the scene lies on the canvas of a session.
#[derive(Clone, Copy)]
struct SceneView {
    viewport_ts: Transform2D,
    eff_scale: f32,
    target_size: [u32; 2],
}

impl SceneView {
    fn of(session: &GpuReplaySession<'_>) -> Self {
        Self {
            viewport_ts: session.viewport_ts,
            eff_scale: session.eff_scale,
            target_size: session.target_size,
        }
    }

    fn set(self, session: &mut GpuReplaySession<'_>) {
        session.viewport_ts = self.viewport_ts;
        session.eff_scale = self.eff_scale;
        session.target_size = self.target_size;
    }

    /// The same scene in a picture; both axes of a lattice have one scale.
    fn placed(self, [[scale, x], [_, y]]: [[f64; 2]; 2], side: u32) -> Self {
        let ts = self.viewport_ts;
        let scaled = |v: f32, shift: f64| (f64::from(v) * scale + shift) as f32;
        Self {
            viewport_ts: Transform2D {
                m00: scaled(ts.m00, 0.0),
                m01: scaled(ts.m01, 0.0),
                m02: scaled(ts.m02, x),
                m10: scaled(ts.m10, 0.0),
                m11: scaled(ts.m11, 0.0),
                m12: scaled(ts.m12, y),
            },
            eff_scale: scaled(self.eff_scale, 0.0),
            target_size: [side; 2],
        }
    }
}

/// Calls `draw` with an empty frame over every picture of `axes` and returns the cells that these make, each sample those of one pass.
///
/// Only cells whose sample lies between the edges of `kept` on the canvas are written, if there are any. `below` are cells of the same lattice that all is laid over. `draw` finds the scene where the session says it is, and must close all that it opens. The frame holds the texels that the cells read, or all of the picture if `is_whole`, because something that is drawn reads others.
pub(super) fn draw_pictures<'a>(
    session: &mut GpuReplaySession<'a>,
    axes: &[PictureAxis; 2],
    is_whole: bool,
    kept: Option<[[f64; 2]; 2]>,
    below: Option<&PooledTexture>,
    mut draw: impl FnMut(&mut GpuReplaySession<'a>) -> DesignResult<()>,
) -> DesignResult<PooledTexture> {
    let cells = session.acquire_frame_color(axes.each_ref().map(|axis| axis.cells))?;
    let clear = wgpu::Color::TRANSPARENT;
    drop(begin_cleared_pass(
        &mut session.encoder,
        &view_of(&cells),
        clear,
    ));
    let canvas = SceneView::of(session);
    let [across, down] = axes;
    let parts = (down.parts.iter()).flat_map(|y| across.parts.iter().map(move |x| [x, y]));
    let draw_all = |session: &mut GpuReplaySession<'a>| {
        for part in parts {
            for pass in 0..PASS_COUNT {
                let side = across.side();
                let placement = [0, 1].map(|axis: usize| axes[axis].placement(part[axis], pass));
                canvas.placed(placement, side).set(session);
                let (corner, size) = if is_whole {
                    ([0; 2], [side; 2])
                } else {
                    let texels = part.map(|part| &part.texels);
                    (texels.map(|t| t.start), texels.map(|t| t.len() as u32))
                };
                session.push_target_frame(size, corner, clear)?;
                let whole = Region::full(session.target_size).seen_from(corner.map(i64::from));
                session.current_frame_mut()?.whole = whole;
                draw(session)?;
                let picture = session.pop_target_frame()?;
                let picture = (picture.samples(), corner);
                let kept = kept.map(|edges| {
                    [0, 1]
                        .map(|axis: usize| axes[axis].cells_between(part[axis], pass, edges[axis]))
                });
                reduce(session, axes, (part, kept), pass, (picture, below), &cells)?;
            }
        }
        Ok(())
    };
    let drawn = draw_all(session);
    canvas.set(session);
    drawn.map(|()| cells)
}

/// Writes the cells of one part and pass into its sample of `cells`; `corner` is the first texel that `picture` holds.
fn reduce(
    session: &mut GpuReplaySession<'_>,
    axes: &[PictureAxis; 2],
    (part, kept): ([&PicturePart; 2], Option<[Range<i32>; 2]>),
    pass: usize,
    ((picture, corner), below): ((&wgpu::TextureView, [i32; 2]), Option<&PooledTexture>),
    cells: &PooledTexture,
) -> DesignResult<()> {
    let per_cell = axes[0].per_cell();
    // The texels of a part fill whole cells.
    let size = part.map(|part| part.texels.len() as u32 / per_cell);
    session.charge(covers_cost(1, u64::from(per_cell * per_cell), size))?;
    let is_export = session.rounding == FigmaRounding::Export;
    let uniform = upload_uniform(session, UNIFORM_BYTES, |out| {
        for part in part {
            out.write_i32(part.offset)?;
        }
        for at in corner {
            out.write_i32(at)?;
        }
        let [across, down] = axes.each_ref().map(|axis| axis.halves(pass));
        out.write_vec4_u32([across[0], across[1], down[0], down[1]])?;
        out.write_vec4_u32([
            per_cell,
            pass as u32,
            u32::from(is_export),
            u32::from(below.is_some()),
        ])
    })?;
    let pipes = &session.pipes.picture;
    let below = below.map_or_else(|| session.pipes.dummies.dummy_msaa_4x_rgba.clone(), view_of);
    let inputs = [uniform.binding(), View(picture), View(&below)];
    let inputs = bind_group(session, &pipes.layout, &inputs);
    let first = part.map(|part| (part.texels.start / per_cell as i32 + part.offset) as u32);
    let target = view_of(cells);
    let ops = wgpu::Operations {
        load: wgpu::LoadOp::Load,
        store: wgpu::StoreOp::Store,
    };
    let mut target = session
        .encoder
        .begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("picture"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target,
                depth_slice: None,
                resolve_target: None,
                ops,
            })],
            ..Default::default()
        });
    let written = [0, 1].map(|axis: usize| {
        let (start, end) = (first[axis], first[axis] + size[axis]);
        let Some(kept) = &kept else {
            return [start, end - start];
        };
        let within = |at: i32| (at.max(0) as u32).clamp(start, end);
        let from = within(kept[axis].start);
        [from, within(kept[axis].end).max(from) - from]
    });
    let [[x, width], [y, height]] = written;
    if width == 0 || height == 0 {
        return Ok(());
    }
    target.set_scissor_rect(x, y, width, height);
    target.set_pipeline(&pipes.reduce);
    target.set_bind_group(0, &inputs, &[]);
    target.draw(0..3, 0..1);
    Ok(())
}

/// Draws the content of a layer blurred into its frame, which is the current one and empty; `draw` draws it as it is, and `reads_canvas` if it has background blurs.
pub fn draw_blurred_layer<'a>(
    session: &mut GpuReplaySession<'a>,
    radius: f32,
    reads_canvas: bool,
    mut draw: impl FnMut(&mut GpuReplaySession<'a>) -> DesignResult<()>,
) -> DesignResult<()> {
    let frame = session.current_frame()?;
    let (origin, full) = (frame.origin, Region::full(frame.size));
    let Some(seen) = session.visible_area(full.min, full.max)? else {
        // For the sake of its diagnostics.
        return draw(session);
    };
    let lattice = Lattice::new(f64::from(radius) * f64::from(session.eff_scale));
    let axes = [0, 1].map(|axis: usize| {
        let on_root = |at: u32| at as i32 + origin[axis];
        PictureAxis::new(
            lattice,
            axis,
            on_root(seen.min[axis])..on_root(seen.max[axis]),
        )
    });
    let cells = draw_pictures(session, &axes, reads_canvas, None, None, draw)?;
    let cells = blur_picture(session, lattice, cells, false)?;
    show_layer(session, seen, &axes, &cells)
}
