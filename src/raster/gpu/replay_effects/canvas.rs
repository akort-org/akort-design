//! What a background blur sees: the page behind the export, then every open frame from the root inwards.

use std::sync::Arc;

use wgpu::BindingResource::TextureView as View;

use super::super::device::PooledTexture;
use super::super::flatten::FlattenedPath;
use super::super::pack::{COMPOSITE_MODE_BG_BLUR_LERP, COMPOSITE_MODE_PRESENT};
use super::super::pipelines::{
    COLOR_FORMAT, Program, Target, bind_group_layout, texture_type, uniform_type,
};
use super::super::replay::{path_data, replay_commands};
use super::super::replay_draw::DrawState;
use super::super::replay_state::{FrameArea, GpuReplaySession, clear_color, fills_area, internal};
use super::super::shaders::CANVAS_WGSL;
use super::blur::run_exact_or_pyramid_blur;
use super::passes::{
    Region, begin_cleared_pass, bind_group, composite_groups, composite_pass, covers_cost,
    duplicate, layer_over, region_uniform, size_of_texture, upload_uniform, view_of,
};
use super::{LayerStack, RGBA8, pop_layer_samples, push_layer_frame};
use crate::error::DesignResult;
use crate::ir::{BlendMode, ColorRgba};
use crate::raster::display_list::{DisplayList, PaintCmd, ResolvedPaint};
use crate::raster::effects::{CanvasPage, clamp_effect_sigma};
use crate::raster::exact::over;
use crate::raster::halo::{BACKDROP_FILL_DOUBLINGS, BACKDROP_FILL_RADIUS};
use crate::raster::paint::background_bytes;

const UNIFORM_BYTES: usize = 32;

#[derive(Debug)]
pub struct CanvasPipelines {
    layout: wgpu::BindGroupLayout,
    over: wgpu::RenderPipeline,
}

impl CanvasPipelines {
    pub(in crate::raster::gpu) fn new(device: &wgpu::Device) -> Self {
        let msaa = texture_type(wgpu::TextureSampleType::Float { filterable: false }, true);
        let types = [uniform_type(UNIFORM_BYTES, false), msaa, msaa];
        let layout = bind_group_layout(device, "canvas", &types);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("canvas.wgsl"),
            source: wgpu::ShaderSource::Wgsl(CANVAS_WGSL.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("canvas"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let program = Program::fullscreen(&module, &pipeline_layout, "vs_fullscreen");
        let target = Target::msaa(COLOR_FORMAT);
        let over = program.pipeline(device, "canvas_over_4x", "fs_canvas_over", target);
        Self { layout, over }
    }
}

/// What the frames of a canvas are laid on; its pixels are those of the canvas.
enum Ground {
    Flat([u8; 4]),
    Samples(PooledTexture),
}

/// What a background blur sees, over a region of the current frame.
pub(super) struct Canvas {
    pub(super) samples: PooledTexture,
    /// Stands in for all samples where the holes in them had to be closed.
    pub(super) average: Option<PooledTexture>,
    /// Whether all samples are opaque but for those that a clip hides, so that their alpha is what weighs.
    pub(super) is_opaque: bool,
}

/// The canvas in `region` of the current frame.
///
/// `turned` is the box of a glass that is not upright, in pixels of `region`. Frames meet sample by sample. Whether the page is one colour is decided over `whole`, the pixels a blur reads if nothing is cropped, so that every crop is drawn alike.
pub(super) fn canvas_behind(
    session: &mut GpuReplaySession<'_>,
    draw: &DrawState,
    layers: &LayerStack,
    dl: &DisplayList,
    region: Region,
    whole: Region,
    turned: Option<FlattenedPath>,
) -> DesignResult<Canvas> {
    let (underlay, page) = layers.page(dl);
    let ground = match underlay {
        Some(underlay) => match flat_bytes(session, underlay, whole)? {
            Some(bytes) => Ground::Flat(bytes),
            None => Ground::Samples(underlay_samples(session, underlay, region)?),
        },
        None => Ground::Flat([0; 4]),
    };
    let frames = canvas_frames(session, layers).collect::<Vec<_>>();
    let canvas = frames.into_iter().try_fold(ground, |below, at| {
        frame_over(session, at, &below, region).map(Ground::Samples)
    })?;
    let Ground::Samples(samples) = canvas else {
        return Err(internal("a background blur outside of every frame"));
    };
    if page == CanvasPage::Opaque {
        let cuts = clip_samples(session, draw, dl, &samples, region, turned)?;
        return Ok(Canvas {
            is_opaque: true,
            samples: cuts.unwrap_or(samples),
            average: None,
        });
    }
    let average = if page == CanvasPage::Unknown {
        let size = region.size();
        let uniform = region_uniform(COMPOSITE_MODE_PRESENT, [0; 2], size, size);
        let resolve = &session.pipes.resolve_msaa_rgba_1x;
        let view = view_of(&samples);
        let textures = [None, None, Some(&view)];
        let average = composite_pass(session, resolve, RGBA8, size, uniform, textures)?;
        Some(fill_holes(session, average)?)
    } else {
        None
    };
    Ok(Canvas {
        samples,
        average,
        is_opaque: false,
    })
}

/// `samples` of `region` without those that open clips hide or that lie beside the box of a `turned` glass; `None` if that leaves all.
///
/// Figma shows there what the content of a round clip is without it. The canvas does not hold that, and what lies beside the clip is further from it than nothing.
fn clip_samples(
    session: &mut GpuReplaySession<'_>,
    draw: &DrawState,
    dl: &DisplayList,
    samples: &PooledTexture,
    region: Region,
    turned: Option<FlattenedPath>,
) -> DesignResult<Option<PooledTexture>> {
    let size = region.size();
    push_layer_frame(session, region)?;
    let whole = FrameArea::full(size);
    let mut open = 0;
    for clip in draw.open_clips() {
        let flat = clip.flatten(session, dl)?;
        let cuts = if clip.inverted {
            !FrameArea::touching(flat.cover_bbox).misses(whole)
        } else {
            !fills_area(&flat, whole)
        };
        if cuts {
            session.push_clip(Arc::new(flat), clip.inverted)?;
            open += 1;
        }
    }
    if let Some(turned) = turned {
        session.push_clip(Arc::new(turned), false)?;
        open += 1;
    }
    let all = Region::full(size);
    if open > 0
        && let Some(visible) = session.visible_area(all.min, all.max)?
    {
        session.charge(covers_cost(1, 1, visible.size()))?;
        // The shader copies the samples outside of its region.
        let uniform = region_uniform(COMPOSITE_MODE_BG_BLUR_LERP, [0; 2], [0; 2], size);
        let view = view_of(samples);
        let copy = composite_groups(session, uniform, [None, None, Some(&view)])?;
        let clipped = session.sync_clips(visible)?;
        let pipeline = session.pipes.bg_blur_lerp_full_4x.select(clipped);
        copy.draw(session.frame_pass(visible)?, pipeline);
    }
    for _ in 0..open {
        session.pop_clip()?;
    }
    let cut = pop_layer_samples(session)?;
    Ok((open > 0).then_some(cut.texture))
}

/// The open frames that a canvas consists of, from the root of the list inwards.
fn canvas_frames(
    session: &GpuReplaySession<'_>,
    layers: &LayerStack,
) -> impl Iterator<Item = usize> {
    let (root, frames) = (layers.root_frame(), session.target_stack.len());
    // Another frame holds the pixels of the one below it already.
    (root..frames).filter(move |&at| at + 1 == frames || !layers.continues_parent(at + 1))
}

/// The pixels of the current frame that every frame of the canvas holds; `None` when there are none.
///
/// A layer may reach beyond the frames below it, for the sake of its blur or because nothing of it shows, so only these have a canvas behind them.
pub(super) fn canvas_area(
    session: &GpuReplaySession<'_>,
    layers: &LayerStack,
) -> DesignResult<Option<Region>> {
    let current = session.current_frame()?;
    let mut area = Some(Region::full(current.size));
    for index in canvas_frames(session, layers) {
        let frame = &session.target_stack[index];
        let corner = [0, 1]
            .map(|axis: usize| i64::from(current.origin[axis]) - i64::from(frame.origin[axis]));
        let held = Region::full(frame.size).seen_from(corner);
        area = area.and_then(|area| area.intersect(held));
    }
    Ok(area)
}

/// S2 of a layer over what lies below it, two sets of cells of the same size.
pub(super) fn layer_over_cells(
    session: &mut GpuReplaySession<'_>,
    layer: &PooledTexture,
    below: &PooledTexture,
) -> DesignResult<PooledTexture> {
    let size = size_of_texture(below);
    samples_over(
        session,
        (&view_of(layer), [0; 2]),
        &Ground::Samples(below.clone()),
        size,
    )
}

/// S2 of the samples that the open frame `index` has in `region` of the current one over the canvas below it.
fn frame_over(
    session: &mut GpuReplaySession<'_>,
    index: usize,
    below: &Ground,
    region: Region,
) -> DesignResult<PooledTexture> {
    let size = region.size();
    let inner = session.current_frame()?.origin;
    let frame = session.target_stack.get(index);
    let frame = frame.ok_or_else(|| internal("a frame of the canvas is closed"))?;
    let corner = region.origin();
    let shift = [0, 1].map(|axis: usize| corner[axis] + inner[axis] - frame.origin[axis]);
    let fits = [0, 1].into_iter().all(|axis: usize| {
        let end = i64::from(shift[axis]) + i64::from(size[axis]);
        shift[axis] >= 0 && end <= i64::from(frame.size[axis])
    });
    if !fits {
        return Err(internal("a layer lies outside of the frame below it"));
    }
    let above = frame.samples().clone();
    samples_over(session, (&above, shift), below, size)
}

/// `size` samples of `above` from the texel `shift` on over `below`.
fn samples_over(
    session: &mut GpuReplaySession<'_>,
    (above, shift): (&wgpu::TextureView, [i32; 2]),
    below: &Ground,
    size: [u32; 2],
) -> DesignResult<PooledTexture> {
    let pipes = session.pipes;
    let (flat, has_canvas, samples) = match below {
        Ground::Flat(bytes) => (*bytes, 0, pipes.dummies.dummy_msaa_4x_rgba.clone()),
        Ground::Samples(texture) => ([0; 4], 1, view_of(texture)),
    };
    session.charge(covers_cost(1, 3, size))?;
    let uniform = upload_uniform(session, UNIFORM_BYTES, |out| {
        out.write_vec4_u32(flat.map(u32::from))?;
        for value in shift.into_iter().chain([has_canvas, 0]) {
            out.write_i32(value)?;
        }
        Ok(())
    })?;
    let inputs = [uniform.binding(), View(above), View(&samples)];
    let inputs = bind_group(session, &pipes.canvas.layout, &inputs);
    let canvas = session.acquire_frame_color(size)?;
    let target = view_of(&canvas);
    let clear = wgpu::Color::TRANSPARENT;
    let mut pass = begin_cleared_pass(&mut session.encoder, &target, clear);
    pass.set_pipeline(&pipes.canvas.over);
    pass.set_bind_group(0, &inputs, &[]);
    pass.draw(0..3, 0..1);
    drop(pass);
    Ok(canvas)
}

/// The page and the ancestors of the export in `region` of the current frame.
fn underlay_samples(
    session: &mut GpuReplaySession<'_>,
    underlay: &DisplayList,
    region: Region,
) -> DesignResult<PooledTexture> {
    let ([px, py], [x, y]) = (session.current_frame()?.origin, region.origin());
    let page = clear_color(background_bytes(underlay.background));
    let origin = [px + x, py + y];
    session.push_target_frame(region.size(), origin, page)?;
    let canvas = Region::full(session.target_size);
    session.current_frame_mut()?.whole = canvas.seen_from(origin.map(i64::from));
    // Its keys are the indices of the commands of one list.
    let strokes = std::mem::take(&mut session.stroke_cache);
    replay_commands(session, underlay)?;
    session.stroke_cache = strokes;
    let (samples, _) = session.pop_target_frame()?.into_color();
    Ok(samples)
}

/// The one colour that a list has in `region`, counted from the current frame, if solid fills and clips cover all or nothing of it.
pub(super) fn flat_bytes(
    session: &mut GpuReplaySession<'_>,
    underlay: &DisplayList,
    region: Region,
) -> DesignResult<Option<[u8; 4]>> {
    let area = FrameArea::full(region.size());
    let mut bytes = background_bytes(underlay.background);
    for cmd in &underlay.commands {
        let (path, rule, transform, ink) = match cmd {
            PaintCmd::FillPath {
                path,
                fill_rule,
                transform,
                paint: ResolvedPaint::Solid(color),
                blend_mode: BlendMode::Normal | BlendMode::PassThrough,
                opacity,
                ..
            } => {
                let a = color.a * opacity.clamp(0.0, 1.0);
                (path, fill_rule, transform, Some(ColorRgba { a, ..*color }))
            }
            PaintCmd::PushClip {
                path,
                fill_rule,
                transform,
                inverted: false,
            } => (path, fill_rule, transform, None),
            PaintCmd::PopClip => continue,
            _ => return Ok(None),
        };
        let canvas_ts = session.canvas_ts(*transform)?.cropped_at(region.origin());
        let path = path_data(underlay, *path)?;
        let flat = session.flatten_in(path, *rule, &canvas_ts, region.size())?;
        let misses = flat.is_empty() || FrameArea::touching(flat.cover_bbox).misses(area);
        match ink {
            Some(_) if misses => {}
            Some(color) if fills_area(&flat, area) => {
                bytes = over(background_bytes(Some(color)), bytes);
            }
            None if !misses && fills_area(&flat, area) => {}
            _ => return Ok(None),
        }
    }
    Ok(Some(bytes))
}

/// Closes the holes in a canvas from their surroundings, in the same steps as the CPU.
fn fill_holes(
    session: &mut GpuReplaySession<'_>,
    canvas: PooledTexture,
) -> DesignResult<PooledTexture> {
    let sigma = clamp_effect_sigma(BACKDROP_FILL_RADIUS, session.eff_scale);
    let wide = duplicate(session, &canvas)?;
    let mut fill = run_exact_or_pyramid_blur(session, wide, sigma)?;
    for _ in 0..BACKDROP_FILL_DOUBLINGS {
        fill = layer_over(session, &fill, &fill)?;
    }
    layer_over(session, &canvas, &fill)
}
