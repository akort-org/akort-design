//! The backdrop of a glass, drawn once more into the pictures of `exact::lattice` as Figma does.

use std::sync::Arc;

use super::super::device::PooledTexture;
use super::super::layer_bounds::Toucher;
use super::super::replay::{path_data, replay_commands};
use super::super::replay_state::GpuReplaySession;
use super::LayerStack;
use super::canvas::{flat_bytes, layer_over_cells};
use super::glass::blur_picture;
use super::passes::Region;
use super::picture::draw_pictures;
use crate::error::DesignResult;
use crate::ir::Transform2D;
use crate::raster::display_list::{
    Backdrop, BgBlurSpec, DisplayList, PaintCmd, PathData, PathFillRule,
};
use crate::raster::effects::{CanvasPage, is_upright_glass};
use crate::raster::exact::lattice::{Lattice, PictureAxis};

/// What Figma draws again behind a glass, and the boxes that cut it.
pub(super) struct Redrawn {
    backdrop: Backdrop,
    /// Of the glass, as far as the boxes of the open clips leave it, on the canvas along each axis.
    edges: [[f64; 2]; 2],
    /// The box of a glass that is not upright, in the space of its transform.
    turned: Option<(PathData, Transform2D)>,
}

impl Redrawn {
    /// `None` where reading the finished canvas is as good or all there is: over one flat colour, and over a page that is not known to be opaque.
    ///
    /// `below` is the command that starts the node of the glass, `glass` its box in pixels of the current frame and `whole` all that its blur reads there.
    pub(super) fn new(
        session: &mut GpuReplaySession<'_>,
        layers: &LayerStack,
        dl: &DisplayList,
        spec: &BgBlurSpec,
        lattice: Lattice,
        below: usize,
        (glass, whole): ([f64; 4], Region),
    ) -> DesignResult<Option<Self>> {
        let (Some(underlay), CanvasPage::Opaque) = layers.page(dl) else {
            return Ok(None);
        };
        let (Some(page), ts) = (underlay.background, session.viewport_ts) else {
            return Ok(None);
        };
        if ts.m01 != 0.0 || ts.m10 != 0.0 || ts.m00 <= 0.0 || ts.m11 <= 0.0 {
            return Ok(None);
        }
        let origin = session.current_frame()?.origin.map(f64::from);
        let seen: [f64; 4] = std::array::from_fn(|at| {
            let axis = at % 2;
            let (scale, shift) = [(ts.m00, ts.m02), (ts.m11, ts.m12)][axis];
            (glass[at] + origin[axis] - f64::from(shift)) / f64::from(scale)
        });
        // Edges may move to the grid of the picture, and a cell at the edge may hold what lies beside the glass.
        let margin = 1.0 + 4.0 / f64::from(ts.m00).min(f64::from(ts.m11));
        let around = [
            seen[0] - margin,
            seen[1] - margin,
            seen[2] + margin,
            seen[3] + margin,
        ];
        let (size, eff_scale) = (session.target_size, session.eff_scale);
        let toucher = |list| Toucher::new(list, ts, eff_scale, size, around);
        let mut touchers = [toucher(underlay), toucher(dl)];
        let backdrop = dl.backdrop(
            below,
            around.map(|v| v as f32),
            page,
            lattice.reduces_round_clips(),
            session.budget,
            |list, cmd| touchers[usize::from(std::ptr::eq(list, dl))].touches(cmd),
        )?;
        if backdrop.inside.is_none() && flat_bytes(session, &backdrop.below, whole)?.is_some() {
            return Ok(None);
        }
        let turned = if is_upright_glass(spec.transform) {
            None
        } else {
            let own_box = PathData::rect(path_data(dl, spec.path)?.bounds);
            Some((own_box, spec.transform))
        };
        Ok(Some(Self {
            backdrop,
            edges: [0, 1].map(|axis: usize| [axis, axis + 2].map(|at| glass[at] + origin[axis])),
            turned,
        }))
    }

    /// The cells that show the blurred backdrop in `seen` of the current frame; their alpha says what has a weight.
    pub(super) fn blurred(
        &self,
        session: &mut GpuReplaySession<'_>,
        lattice: Lattice,
        seen: Region,
    ) -> DesignResult<([PictureAxis; 2], PooledTexture)> {
        let origin = session.current_frame()?.origin;
        let axes_of = |lattice: Lattice| {
            [0, 1].map(|axis: usize| {
                let on_root = |at: i64| at as i32 + origin[axis];
                let seen = on_root(seen.min[axis])..on_root(seen.max[axis]);
                PictureAxis::new(lattice, axis, seen)
            })
        };
        // Its keys are the indices of the commands of one list.
        let strokes = std::mem::take(&mut session.stroke_cache);
        // Both have the same cells.
        let axes = axes_of(lattice.straight());
        let mut cells = self.pictures(session, &axes, &self.backdrop.below);
        if let (Ok(ground), Some(inside)) = (&cells, &self.backdrop.inside) {
            let layer = self.pictures(session, &axes_of(lattice), inside);
            cells = layer.and_then(|layer| layer_over_cells(session, &layer, ground));
        }
        session.stroke_cache = strokes;
        let cells = blur_picture(session, lattice.straight(), cells?, true)?;
        Ok((axes, cells))
    }

    /// The cells of one of the lists, which the box of the glass cuts as a whole.
    fn pictures(
        &self,
        session: &mut GpuReplaySession<'_>,
        axes: &[PictureAxis; 2],
        list: &DisplayList,
    ) -> DesignResult<PooledTexture> {
        // Such a layer blurs what lies around it, too.
        let reads_around = list.commands.iter().any(|cmd| match cmd {
            PaintCmd::PushPassThroughLayer {
                layer_blur_radius, ..
            } => layer_blur_radius.is_some_and(|radius| radius > 0.0),
            _ => false,
        });
        draw_pictures(session, axes, reads_around, Some(self.edges), |session| {
            self.draw(session, list)
        })
    }

    fn draw(&self, session: &mut GpuReplaySession<'_>, list: &DisplayList) -> DesignResult<()> {
        if let Some((path, transform)) = &self.turned {
            let canvas_ts = session.canvas_ts(*transform)?;
            let flat = session.flatten(path, PathFillRule::NonZero, &canvas_ts)?;
            session.push_clip(Arc::new(flat), false)?;
        }
        replay_commands(session, list)?;
        if self.turned.is_some() {
            session.pop_clip()?;
        }
        Ok(())
    }
}
