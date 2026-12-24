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
use crate::raster::display_list::{BgBlurSpec, DisplayList, PaintCmd, PathData, PathFillRule};
use crate::raster::effects::{CanvasPage, is_upright_glass};
use crate::raster::exact::lattice::{Lattice, PictureAxis};

/// What Figma draws again behind a glass, and the boxes that cut it.
pub(super) struct Redrawn {
    list: DisplayList,
    /// Of the glass, as far as the boxes of the open clips leave it, in the scene.
    seen: PathData,
    /// The box of a glass that is not upright, in the space of its transform.
    turned: Option<(PathData, Transform2D)>,
}

impl Redrawn {
    /// `None` where reading the finished canvas is as good or all there is: over one flat colour, and over a page that is not known to be opaque.
    ///
    /// `below` is the command that starts the node of the glass, and `glass` its box in pixels of the current frame.
    pub(super) fn new(
        session: &mut GpuReplaySession<'_>,
        layers: &LayerStack,
        dl: &DisplayList,
        spec: &BgBlurSpec,
        below: usize,
        glass: [f64; 4],
        whole: Region,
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
        let to_scene = |at: usize| {
            let axis = at % 2;
            let (scale, shift) = [(ts.m00, ts.m02), (ts.m11, ts.m12)][axis];
            (glass[at] + origin[axis] - f64::from(shift)) / f64::from(scale)
        };
        let seen: [f64; 4] = std::array::from_fn(to_scene);
        // Commands need no exact bounds, and edges may move to the grid of the picture.
        let around = [seen[0] - 1.0, seen[1] - 1.0, seen[2] + 1.0, seen[3] + 1.0];
        let (size, eff_scale) = (session.target_size, session.eff_scale);
        let toucher = |list| Toucher::new(list, ts, eff_scale, size, around);
        let mut touchers = [toucher(underlay), toucher(dl)];
        let list = dl.backdrop(
            below,
            around.map(|v| v as f32),
            page,
            session.budget,
            |list, cmd| touchers[usize::from(std::ptr::eq(list, dl))].touches(cmd),
        )?;
        if flat_bytes(session, &list, whole)?.is_some() {
            return Ok(None);
        }
        let turned = if is_upright_glass(spec.transform) {
            None
        } else {
            let own_box = PathData::rect(path_data(dl, spec.path)?.bounds);
            Some((own_box, spec.transform))
        };
        Ok(Some(Self {
            list,
            seen: PathData::rect(seen.map(|v| v as f32)),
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
        let axes = [0, 1].map(|axis: usize| {
            let on_root = |at: i64| at as i32 + origin[axis];
            PictureAxis::new(
                lattice,
                axis,
                on_root(seen.min[axis])..on_root(seen.max[axis]),
            )
        });
        // Its keys are the indices of the commands of one list.
        let strokes = std::mem::take(&mut session.stroke_cache);
        // Such a layer blurs what lies around it, too.
        let reads_around = self.list.commands.iter().any(|cmd| {
            matches!(cmd, PaintCmd::PushPassThroughLayer { layer_blur_radius: Some(radius), .. } if *radius > 0.0)
        });
        let cells = draw_pictures(session, &axes, reads_around, |session| self.draw(session));
        session.stroke_cache = strokes;
        let cells = blur_picture(session, lattice, cells?, true)?;
        Ok((axes, cells))
    }

    fn draw(&self, session: &mut GpuReplaySession<'_>) -> DesignResult<()> {
        let upright = (&self.seen, Transform2D::identity());
        let turned = self.turned.as_ref().map(|(path, ts)| (path, *ts));
        let mut open = 0;
        for (path, transform) in [upright].into_iter().chain(turned) {
            let canvas_ts = session.canvas_ts(transform)?;
            let flat = session.flatten(path, PathFillRule::NonZero, &canvas_ts)?;
            session.push_clip(Arc::new(flat), false)?;
            open += 1;
        }
        replay_commands(session, &self.list)?;
        for _ in 0..open {
            session.pop_clip()?;
        }
        Ok(())
    }
}
