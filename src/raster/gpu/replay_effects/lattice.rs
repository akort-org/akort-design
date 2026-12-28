//! Shadows without a closed form: one cover per shadow that interpolates the cells of `exact::lattice`.

use std::sync::Arc;

use super::super::pack::blend_id;
use super::super::pipelines::{
    COLOR_FORMAT, ClipPair, Program, Target, bind_group_layout, depth_stencil, storage_type,
    texture_type, uniform_type,
};
use super::super::replay::path_data;
use super::super::replay_draw::{DrawState, boolean_samples, path_samples};
use super::super::replay_state::{
    FrameArea, GpuReplaySession, MAX_DRAW_TEXEL_OPS, UploadKind, UploadSlice, strip_areas,
};
use super::super::shaders::LATTICE_WGSL;
use super::Shadow;
use super::passes::{Region, bind_group, covers_cost, frame_region, upload_uniform, view_of};
use crate::error::DesignResult;
use crate::raster::display_list::{DisplayList, EffectSource};
use crate::raster::effects::CanvasScale;
use crate::raster::exact::lattice::{LatticeShadow, LatticeTables, TILE_TEXELS};
use crate::raster::exact::{FigmaRounding, PASS_COUNT};
use crate::raster::push_diagnostic_dedup_into;
use crate::raster::raster_shadow::{
    Caster, RasterShadow, ShadowImageMasks, left_out_spread, raster_shadow,
};
use crate::raster::transform2d_to_skia;

const UNIFORM_BYTES: usize = 112;
const STEP_BYTES: usize = 12;
const CELL_BYTES: usize = 4;
/// Most bytes of cells for one cover; its tables, the packed copy of them and that of wgpu are in host memory at the same time.
const MAX_COVER_CELL_BYTES: usize = 32 * 1024 * 1024;
/// Per sample: two steps, the noise, the backdrop, the own shape and four cells for each of at most four planes.
const SAMPLE_LOADS: u64 = 21;

#[derive(Debug)]
pub struct LatticePipelines {
    layout: wgpu::BindGroupLayout,
    covers: ClipPair<wgpu::RenderPipeline>,
}

impl LatticePipelines {
    pub(in crate::raster::gpu) fn new(device: &wgpu::Device) -> Self {
        let float = wgpu::TextureSampleType::Float { filterable: false };
        let types = [
            uniform_type(UNIFORM_BYTES, false),
            storage_type(STEP_BYTES),
            storage_type(CELL_BYTES),
            texture_type(float, true),
            texture_type(wgpu::TextureSampleType::Uint, false),
            texture_type(float, true),
        ];
        let layout = bind_group_layout(device, "lattice", &types);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("lattice.wgsl"),
            source: wgpu::ShaderSource::Wgsl(LATTICE_WGSL.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("lattice"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let program = Program::fullscreen(&module, &pipeline_layout, "vs_fullscreen");
        let covers = ClipPair::new(|depth_compare| {
            let state = depth_stencil(depth_compare, false, wgpu::StencilState::default());
            let target = Target::msaa(COLOR_FORMAT).depth_stencil(state);
            program.pipeline(device, "lattice_4x", "fs_lattice", target)
        });
        Self { layout, covers }
    }
}

/// Which samples of a node its shadow covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OwnSamples {
    /// The shadow shows behind the node as well.
    All,
    Outside,
    Inside,
}

/// Draws a drop shadow, or an inner one if it covers the samples `Inside`; `false` for one with hard edges, which this does not draw.
pub(super) fn draw_raster_shadow(
    session: &mut GpuReplaySession<'_>,
    draw: &mut DrawState,
    dl: &DisplayList,
    shadow: &Shadow,
    images: &ShadowImageMasks,
    offset: [f64; 2],
    shown: OwnSamples,
) -> DesignResult<bool> {
    let viewport = transform2d_to_skia(session.viewport_ts);
    let scale = CanvasScale {
        viewport,
        shift: [viewport.tx, viewport.ty].map(f64::from),
        eff_scale: session.eff_scale,
    };
    let caster = Caster {
        source: shadow.source,
        offset,
        radius: shadow.radius,
        spread: shadow.spread,
        color: shadow.color,
        is_inner: shown == OwnSamples::Inside,
        is_layered: shadow.is_layered,
    };
    let Some(found) = raster_shadow(dl, caster, images, scale, (session.rounding, session.look))?
    else {
        return Ok(false);
    };
    if let Some(diagnostic) = left_out_spread(shadow.source, shadow.spread) {
        push_diagnostic_dedup_into(session.diagnostics, diagnostic);
    }
    let region = frame_region(found.reach, session.current_frame()?.origin);
    let Some(seen) = session.visible_area(region.min, region.max)? else {
        return Ok(true);
    };
    let mut owned_mask = None;
    let own = match shadow.source {
        _ if shown == OwnSamples::All => None,
        EffectSource::Boolean(id) | EffectSource::SpreadBoolean { own: id, .. } => {
            let own = boolean_samples(session, draw, dl, id, Region::of(seen))?;
            if own.is_none() && shown == OwnSamples::Inside {
                return Ok(true);
            }
            own
        }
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
        } if shown == OwnSamples::Outside && found.cutout.is_some() => {
            owned_mask = path_samples(session, dl, (path, fill_rule, transform), Region::of(seen))?;
            owned_mask
                .as_ref()
                .map(|tex| (view_of(tex), seen.min.map(|v| v as i32)))
        }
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
        } => {
            let canvas_ts = session.canvas_ts(transform)?;
            let outline = session.flatten(path_data(dl, path)?, fill_rule, &canvas_ts)?;
            session.push_clip(Arc::new(outline), shown == OwnSamples::Outside)?;
            cover(session, &found, region, shadow, (None, shown))?;
            session.pop_clip()?;
            return Ok(true);
        }
    };
    cover(session, &found, region, shadow, (own, shown))?;
    drop(owned_mask);
    Ok(true)
}

fn cutout_bytes(has_cutout: bool, width: u32, height: u32) -> usize {
    if !has_cutout {
        return 0;
    }
    let pixels = (width as usize).saturating_mul(height as usize);
    pixels.div_ceil(8).saturating_mul(CELL_BYTES)
}

/// `own` bounds the shadow sample by sample as `shown` says and starts at the given pixel of the frame.
fn cover(
    session: &mut GpuReplaySession<'_>,
    found: &RasterShadow,
    region: Region,
    shadow: &Shadow,
    own: (Option<(wgpu::TextureView, [i32; 2])>, OwnSamples),
) -> DesignResult<()> {
    let Some(visible) = session.visible_area(region.min, region.max)? else {
        return Ok(());
    };
    let binding = session.ctx.limits.max_storage_buffer_binding_size;
    let most = MAX_COVER_CELL_BYTES.min(usize::try_from(binding).unwrap_or(usize::MAX));
    let [width, height] = visible.size();
    let has_cutout = own.1 == OwnSamples::Outside && own.0.is_some() && found.cutout.is_some();
    let needed = found
        .lattice
        .cell_bytes(width, height)
        .saturating_add(cutout_bytes(has_cutout, width, height));
    if needed <= most {
        return cover_part(session, found, visible, shadow, &own);
    }
    // No tile reads the cells of another, so every texel gets the same as from one cover.
    let origin = session.current_frame()?.origin;
    for part in visible.blocks(origin, block_texels(&found.lattice, has_cutout, most)) {
        session.submit_full()?;
        cover_part(session, found, part, shadow, &own)?;
    }
    Ok(())
}

/// Side of the largest block of whole tiles whose cells take at most so many bytes, or of one tile.
fn block_texels(lattice: &LatticeShadow, has_cutout: bool, most: usize) -> i32 {
    let sides = (2..).map(|tiles| tiles * TILE_TEXELS as u32);
    let fitting = sides.take_while(|side| {
        lattice
            .cell_bytes(*side, *side)
            .saturating_add(cutout_bytes(has_cutout, *side, *side))
            <= most
    });
    fitting.last().unwrap_or(TILE_TEXELS as u32) as i32
}

/// [`cover`] of a `visible` area whose cells fit into one binding.
fn cover_part(
    session: &mut GpuReplaySession<'_>,
    found: &RasterShadow,
    visible: FrameArea,
    shadow: &Shadow,
    (own, shown): &(Option<(wgpu::TextureView, [i32; 2])>, OwnSamples),
) -> DesignResult<()> {
    let shown = *shown;
    let origin = session.current_frame()?.origin;
    let [width, height] = visible.size();
    let has_cutout = shown == OwnSamples::Outside && own.is_some() && found.cutout.is_some();
    let extra_bytes = cutout_bytes(has_cutout, width, height);
    let bytes = found
        .lattice
        .table_bytes(width, height)
        .saturating_add(extra_bytes);
    let host = session.with_reclaim(|s| s.budget.try_reserve(bytes))?;
    let first = [0, 1].map(|axis: usize| origin[axis] + visible.min[axis] as i32);
    let tables = found.lattice.tables(
        first[0]..first[0] + width as i32,
        first[1]..first[1] + height as i32,
    );
    // The cells of an inner shadow hold the light, and without any the shadow is at its darkest.
    let is_inner = shown == OwnSamples::Inside;
    if !is_inner && tables.cells.iter().all(|cell| *cell == [0; PASS_COUNT]) {
        return Ok(());
    }
    let cutout_words = if let (true, Some(cutout)) = (has_cutout, &found.cutout) {
        let pixels = (width as usize).saturating_mul(height as usize);
        let mut words = vec![0_u32; pixels.div_ceil(8)];
        for row in 0..height as usize {
            let ty = first[1] + row as i32;
            for col in 0..width as usize {
                let tx = first[0] + col as i32;
                let idx = row * width as usize + col;
                let mut mask = 0_u32;
                for pass in 0..PASS_COUNT {
                    if cutout.cuts([tx, ty], pass) {
                        mask |= 1_u32 << pass;
                    }
                }
                words[idx >> 3] |= mask << ((idx & 7) * 4);
            }
        }
        words
    } else {
        Vec::new()
    };
    let cutout_offset = tables.cells.len() as u32;
    let [steps, cells] = upload_tables(session, &tables, &cutout_words)?;
    let own_corner = own.as_ref().map_or([0; 2], |(_, corner)| *corner);
    let rounding = session.rounding;
    let is_export = rounding == FigmaRounding::Export;
    let uniform = upload_uniform(session, UNIFORM_BYTES, |out| {
        for value in origin.into_iter().chain(first).chain(own_corner) {
            out.write_i32(value)?;
        }
        out.write_u32(tables.columns.len() as u32)?;
        out.write_u32(tables.stride)?;
        out.write_vec4_u32(tables.planes)?;
        out.write_vec4_u32([
            tables.height,
            blend_id(shadow.blend_mode, rounding),
            match shown {
                _ if own.is_none() => 0,
                OwnSamples::All => 0,
                OwnSamples::Outside => 1,
                OwnSamples::Inside => 2,
            },
            u32::from(is_inner),
        ])?;
        out.write_vec4_f32(found.color)?;
        for edge in found.samples.0 {
            out.write_i32(edge)?;
        }
        out.write_vec4_u32([
            u32::from(is_export),
            u32::from(!cutout_words.is_empty()),
            cutout_offset,
            0,
        ])
    })?;
    drop((tables, cutout_words, host));

    let ops_per_row = covers_cost(1, SAMPLE_LOADS, [width, 1]).submit_ops;
    for strip in strip_areas(visible, ops_per_row, MAX_DRAW_TEXEL_OPS, 1) {
        session.charge(covers_cost(1, SAMPLE_LOADS, strip.size()))?;
        let backdrop = session.copy_backdrop_msaa(strip)?;
        let clipped = session.sync_clips(strip)?;

        let pipes = &session.pipes.lattice;
        let backdrop = view_of(&backdrop);
        let unused = &session.pipes.dummies.dummy_msaa_4x_r16f;
        let inputs = [
            uniform.binding(),
            steps.binding(),
            cells.binding(),
            wgpu::BindingResource::TextureView(&backdrop),
            session.ctx.noise.binding(session.look.dither),
            wgpu::BindingResource::TextureView(own.as_ref().map_or(unused, |(own, _)| own)),
        ];
        let inputs = bind_group(session, &pipes.layout, &inputs);
        let pass = session.frame_pass(strip)?;
        pass.set_pipeline(pipes.covers.select(clipped));
        pass.set_bind_group(0, &inputs, &[]);
        pass.draw(0..3, 0..1);
    }
    Ok(())
}

/// The steps of all columns and then of all rows, and the cells (plus optional packed cutout words).
fn upload_tables(
    session: &mut GpuReplaySession<'_>,
    tables: &LatticeTables,
    cutout_words: &[u32],
) -> DesignResult<[UploadSlice; 2]> {
    let kind = UploadKind::Storage;
    let align = session.default_alignment(kind);
    let count = tables.columns.len() + tables.rows.len();
    let steps = session.upload_records(kind, align, count * STEP_BYTES, |out| {
        let mut steps = tables.columns.iter().chain(&tables.rows);
        steps.try_for_each(|step| {
            out.write_u32(step.low)?;
            out.write_u32(step.high)?;
            out.write_u32(step.share)
        })
    })?;
    let bytes = (tables.cells.len() + cutout_words.len()) * CELL_BYTES;
    let cells = session.upload_records(kind, align, bytes, |out| {
        for cell in &tables.cells {
            out.write_u32(u32::from_le_bytes(*cell))?;
        }
        for &word in cutout_words {
            out.write_u32(word)?;
        }
        Ok(())
    })?;
    Ok([steps, cells])
}
