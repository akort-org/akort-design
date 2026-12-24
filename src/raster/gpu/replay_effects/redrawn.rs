//! The backdrop of a glass, drawn once more into the pictures of `exact::lattice` as Figma does.

use std::sync::Arc;

use super::super::device::PooledTexture;
use super::super::layer_bounds::Toucher;
use super::super::replay::{path_data, replay_commands};
use super::super::replay_state::GpuReplaySession;
use super::LayerStack;
use super::canvas::flat_bytes;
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
    /// Of the glass, as far as the boxes of the open clips leave it, in the scene.
    seen: PathData,
    /// The same on the canvas, along each axis.
    edges: [[f64; 2]; 2],
    /// The box of a glass that is not upright, in the space of its transform.
    turned: Option<(PathData, Transform2D)>,
}

impl Redrawn {
    /// `None` where reading the finished canvas is as good or all there is: over one flat colour, and over a page that is not known to be opaque.
    ///
    /// `splits` asks for the content of a round clip apart, `below` is the command that starts the node of the glass, `glass` its box in pixels of the current frame and `whole` all that its blur reads there.
    pub(super) fn new(
        session: &mut GpuReplaySession<'_>,
        layers: &LayerStack,
        dl: &DisplayList,
        spec: &BgBlurSpec,
        splits: bool,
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
            splits,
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
            seen: PathData::rect(seen.map(|v| v as f32)),
            edges: [0, 1].map(|axis: usize| [axis, axis + 2].map(|at| glass[at] + origin[axis])),
            turned,
        }))
    }

    /// The cells that show the blurred backdrop in `seen` of the current frame; their alpha says what has a weight.
    ///
    /// The lattices have the same cells, for the content of a round clip and for all else.
    pub(super) fn blurred(
        &self,
        session: &mut GpuReplaySession<'_>,
        [ground, inside]: [Lattice; 2],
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
        let axes = axes_of(ground);
        // Texels that are reduced later are cut on their own.
        let edges = (axes[0].per_cell() == 1).then_some(self.edges);
        let mut cells = self.pictures(session, &axes, &self.backdrop.below, edges, None);
        if let (Ok(below), Some(list)) = (&cells, &self.backdrop.inside) {
            cells = self.pictures(session, &axes_of(inside), list, edges, Some(below));
        }
        session.stroke_cache = strokes;
        let cells = blur_picture(session, ground, cells?, true)?;
        Ok((axes, cells))
    }

    /// The cells of one of the lists over those `below`, cut by the box of the glass: as a whole between `edges`, or else texel by texel.
    fn pictures(
        &self,
        session: &mut GpuReplaySession<'_>,
        axes: &[PictureAxis; 2],
        list: &DisplayList,
        edges: Option<[[f64; 2]; 2]>,
        below: Option<&PooledTexture>,
    ) -> DesignResult<PooledTexture> {
        // Such a layer blurs what lies around it, too.
        let reads_around = list.commands.iter().any(|cmd| match cmd {
            PaintCmd::PushPassThroughLayer {
                layer_blur_radius, ..
            } => layer_blur_radius.is_some_and(|radius| radius > 0.0),
            _ => false,
        });
        draw_pictures(session, axes, reads_around, edges, below, |session| {
            self.draw(session, list, edges.is_none())
        })
    }

    fn draw(
        &self,
        session: &mut GpuReplaySession<'_>,
        list: &DisplayList,
        is_cut: bool,
    ) -> DesignResult<()> {
        let upright = is_cut.then(|| (&self.seen, Transform2D::identity()));
        let turned = self.turned.as_ref().map(|(path, ts)| (path, *ts));
        let clips = [upright, turned];
        for (path, transform) in clips.iter().flatten() {
            let canvas_ts = session.canvas_ts(*transform)?;
            let flat = session.flatten(*path, PathFillRule::NonZero, &canvas_ts)?;
            session.push_clip(Arc::new(flat), false)?;
        }
        replay_commands(session, list)?;
        for _ in clips.iter().flatten() {
            session.pop_clip()?;
        }
        Ok(())
    }
}
