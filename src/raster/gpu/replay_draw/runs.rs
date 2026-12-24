//! Text that blends once where its glyphs overlap: one cover over all of them, whose stencil keeps in bit 7 what earlier glyphs cover.

use std::ops::Range;

use wgpu::BindingResource as Binding;

use super::encode::{Fan, PixelRect, bind, msaa_texels, view};
use super::paint::resolve_paint;
use super::{DrawPaint, DrawState, Shape, paint_shape, visible};
use crate::error::DesignResult;
use crate::ir::BlendMode;
use crate::limits::MemoryReservation;
use crate::raster::display_list::{DisplayList, GlyphRun, PaintCmd};
use crate::raster::gpu::device::PooledTexture;
use crate::raster::gpu::flatten::{FlattenedPath, SNAP_PX, WindingRoute};
use crate::raster::gpu::pack::PosVertex;
use crate::raster::gpu::pipelines::{GpuPipelines, RUN_COVERED, paint_uniform_binding};
use crate::raster::gpu::replay::path_data;
use crate::raster::gpu::replay_effects::Region;
use crate::raster::gpu::replay_state::{
    FrameArea, GpuCost, GpuReplaySession, UploadKind, UploadSlice, internal, scissored_fan_cost,
};

/// Glyphs wound together, because no two of them share a pixel box.
#[derive(Debug)]
struct Layer {
    glyphs: Range<usize>,
    area: PixelRect,
}

/// The visible glyphs of a run, in the order they are wound.
#[derive(Debug)]
pub(super) struct RunShape {
    glyphs: Vec<FlattenedPath>,
    layers: Vec<Layer>,
    pub(super) area: PixelRect,
    _reservation: MemoryReservation,
}

/// The least layer for each `[x0, y0, x1, y1]` in which it meets no other box.
fn stack(boxes: &[[f32; 4]]) -> Vec<usize> {
    let extent = |axis: usize| {
        let ends = boxes
            .iter()
            .fold([f32::INFINITY, f32::NEG_INFINITY], |[a, b], found| {
                [a.min(found[axis]), b.max(found[axis + 2])]
            });
        ends[1] - ends[0]
    };
    // Along the longer side the fewest boxes are open at a time.
    let axis = usize::from(extent(0) <= extent(1));
    let mut order: Vec<usize> = (0..boxes.len()).collect();
    order.sort_by(|&a, &b| boxes[a][axis].total_cmp(&boxes[b][axis]));
    let reaches =
        |a: usize, b: usize, axis: usize| boxes[a][axis + 2] + 2.0 * SNAP_PX >= boxes[b][axis];
    let mut layers = vec![0; boxes.len()];
    let (mut open, mut taken) = (Vec::<usize>::new(), Vec::new());
    for at in order {
        open.retain(|&other| reaches(other, at, axis));
        let across = 1 - axis;
        let meets = |&&other: &&usize| reaches(other, at, across) && reaches(at, other, across);
        taken.clear();
        taken.extend(open.iter().filter(meets).map(|&other| layers[other]));
        taken.sort_unstable();
        layers[at] = taken
            .iter()
            .fold(0, |free, &layer| free + usize::from(layer == free));
        open.push(at);
    }
    layers
}

impl RunShape {
    fn new(
        session: &GpuReplaySession<'_>,
        flats: Vec<FlattenedPath>,
        reservation: MemoryReservation,
    ) -> DesignResult<Self> {
        let boxes: Vec<_> = flats.iter().map(|flat| flat.cover_bbox).collect();
        let is_high = |flat: &FlattenedPath| flat.route != WindingRoute::Stencil8;
        let mut placed: Vec<_> = stack(&boxes).into_iter().zip(flats).collect();
        // Glyphs that need a float winding are marked one by one after all others.
        placed.sort_by_key(|(layer, flat)| (is_high(flat), *layer));
        let mut layers: Vec<Layer> = Vec::new();
        let (mut last, mut area) = (None, PixelRect::EMPTY);
        for (at, (layer, flat)) in placed.iter().enumerate() {
            let found = PixelRect::touching(flat.cover_bbox);
            area = area.union(found);
            let key = (!is_high(flat)).then_some(*layer);
            match layers.last_mut() {
                Some(open) if key.is_some() && key == last => {
                    open.glyphs.end = at + 1;
                    open.area = open.area.union(found);
                }
                _ => layers.push(Layer {
                    glyphs: at..at + 1,
                    area: found,
                }),
            }
            last = key;
        }
        let frame = FrameArea::full(session.current_frame()?.size);
        let area = area.intersect(PixelRect::of(Region::of(frame)));
        Ok(Self {
            glyphs: placed.into_iter().map(|(_, flat)| flat).collect(),
            layers,
            area,
            _reservation: reservation,
        })
    }

    /// All fans, the commits between layers and the cover, scissored to `area` in a `frame`.
    pub(super) fn cost(&self, area: FrameArea, frame: [u32; 2]) -> GpuCost {
        let fans = self.glyphs.iter().map(|flat| {
            let cost = scissored_fan_cost(flat, area, frame);
            // The fans of a layer are one draw.
            GpuCost::new(cost.draws.saturating_sub(1), cost.texels)
        });
        let fans = fans.fold(GpuCost::default(), GpuCost::plus);
        let layers = self.layers.len() as u64;
        let covers = msaa_texels(area.size()).saturating_mul(layers);
        fans.plus(GpuCost::new(2 * layers, covers))
    }

    /// Uploads the fans and winds in float what the stencil cannot count.
    pub(super) fn ready(
        &self,
        session: &mut GpuReplaySession<'_>,
        uniform: &UploadSlice,
        visible: FrameArea,
    ) -> DesignResult<ReadyRun> {
        let size = session.current_frame()?.size;
        let quads = self.layers.iter().flat_map(|layer| layer.area.quad());
        let fans: usize = self.glyphs.iter().map(|flat| flat.vertices().len()).sum();
        let bytes = (fans + 6 * self.layers.len()) * PosVertex::SIZE;
        let align = session.default_alignment(UploadKind::Vertex);
        let vertices = session.upload_records(UploadKind::Vertex, align, bytes, |writer| {
            let fans = self.glyphs.iter().flat_map(|flat| flat.vertices());
            fans.copied()
                .chain(quads.clone())
                .try_for_each(|vertex| vertex.write(writer))
        })?;
        let count = |vertices: usize| {
            u32::try_from(vertices).map_err(|_| internal("a glyph run has too many vertices"))
        };
        let (mut layers, mut start) = (Vec::with_capacity(self.layers.len()), 0);
        for layer in &self.layers {
            let glyphs = &self.glyphs[layer.glyphs.clone()];
            let end = start
                + glyphs
                    .iter()
                    .map(|flat| flat.vertices().len())
                    .sum::<usize>();
            let fan = count(start)?..count(end)?;
            let winding = match glyphs {
                [flat] if flat.route != WindingRoute::Stencil8 => {
                    let own = session.upload_vertices(flat.vertices())?;
                    let own = Fan::new(session, flat, Some(own), uniform.clone())?;
                    own.winding(session, size, visible)?
                }
                _ => None,
            };
            let winding = winding.map(|texture| {
                let (layouts, dummies) = (&session.pipes.layouts, &session.pipes.dummies);
                let total = view(&texture);
                let views = [&total, &dummies.dummy_msaa_4x_rg16f].map(Binding::TextureView);
                // Held until the pass is recorded, so that no later glyph reuses the texture.
                (
                    bind(session, &layouts.stencil_bg1_winding_bgl, &views),
                    texture,
                )
            });
            layers.push(ReadyLayer { fan, winding });
            start = end;
        }
        let layout = &session.pipes.layouts.stencil_bg0_bgl;
        let binding = paint_uniform_binding(uniform.buffer.buffer());
        Ok(ReadyRun {
            group: bind(session, layout, &[binding]),
            offset: uniform.dynamic_offset()?,
            vertices,
            quads: count(fans)?,
            layers,
        })
    }
}

struct ReadyLayer {
    fan: Range<u32>,
    winding: Option<(wgpu::BindGroup, PooledTexture)>,
}

/// An uploaded [`RunShape`]; its uniform lives as long as the cover that follows.
pub(super) struct ReadyRun {
    group: wgpu::BindGroup,
    offset: u32,
    /// The fans, then one quad per layer.
    vertices: UploadSlice,
    quads: u32,
    layers: Vec<ReadyLayer>,
}

impl ReadyRun {
    /// Leaves the stencil at 0 exactly where no glyph covers a sample.
    pub(super) fn stencil(&self, pass: &mut wgpu::RenderPass<'_>, pipes: &GpuPipelines) {
        pass.set_bind_group(0, &self.group, &[self.offset]);
        pass.set_vertex_buffer(0, self.vertices.buffer_slice());
        for (layer, quad) in self.layers.iter().zip((self.quads..).step_by(6)) {
            if let Some((winding, _)) = &layer.winding {
                pass.set_pipeline(&pipes.high_winding_to_stencil_4x);
                pass.set_bind_group(1, winding, &[]);
                pass.draw(0..3, 0..1);
            } else {
                pass.set_pipeline(&pipes.stencil_run_4x);
                pass.draw(layer.fan.clone(), 0..1);
            }
            // The cover also tests the bits that the last layer wound.
            if quad + 6 < self.vertex_count() {
                pass.set_pipeline(&pipes.stencil_run_commit_4x);
                pass.set_stencil_reference(RUN_COVERED);
                pass.draw(quad..quad + 6, 0..1);
                pass.set_stencil_reference(0);
            }
        }
    }

    fn vertex_count(&self) -> u32 {
        self.quads + 6 * self.layers.len() as u32
    }
}

/// Draws the run that starts at `idx` as one shape and returns the command after it; `None` if its glyphs may be drawn one by one.
pub fn draw_glyph_run(
    session: &mut GpuReplaySession<'_>,
    _draw: &mut DrawState,
    dl: &DisplayList,
    idx: usize,
) -> DesignResult<Option<usize>> {
    let Some(run) = dl.glyph_run_at(idx).map(GlyphRun::commands) else {
        return Ok(None);
    };
    let Some(PaintCmd::FillPath {
        transform,
        node_size,
        paint,
        blend_mode,
        opacity,
        ..
    }) = dl.commands.get(idx).filter(|_| run.len() > 1)
    else {
        return Ok(None);
    };
    let paint = DrawPaint {
        transform: *transform,
        node_size: *node_size,
        paint,
        blend_mode: *blend_mode,
        opacity: *opacity,
    };
    let Some(ready) = resolve_paint(session, dl, &paint)? else {
        return Ok(None);
    };
    if matches!(blend_mode, BlendMode::PassThrough | BlendMode::Normal) && ready.is_direct() {
        return Ok(None);
    }
    let bytes = run.len() * (size_of::<FlattenedPath>() + size_of::<[usize; 4]>());
    let reservation = session.with_reclaim(|s| s.budget.try_reserve(bytes))?;
    let mut flats = Vec::with_capacity(run.len());
    for cmd in &dl.commands[run.clone()] {
        let PaintCmd::FillPath {
            path,
            fill_rule,
            transform,
            ..
        } = cmd
        else {
            return Err(internal("a glyph run holds more than fills"));
        };
        let canvas_ts = session.canvas_ts(*transform)?;
        let flat = session.flatten(path_data(dl, *path)?, *fill_rule, &canvas_ts)?;
        if visible(session, PixelRect::touching(flat.cover_bbox))?.is_some() {
            flats.push(flat);
        }
    }
    if !flats.is_empty() {
        let shape = RunShape::new(session, flats, reservation)?;
        paint_shape(session, Shape::Run(&shape), &ready, *blend_mode)?;
    }
    Ok(Some(run.end))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "runs_tests.rs"]
mod tests;
