//! The backdrop of a glass, drawn once more into the pictures of `exact::lattice` as Figma does.

use std::sync::Arc;

use super::super::device::PooledTexture;
use super::super::replay::{path_data, replay_commands};
use super::super::replay_state::GpuReplaySession;
use super::LayerStack;
use super::canvas::flat_bytes;
use super::glass::{blur_boxed, blur_picture};
use super::passes::{Region, begin_cleared_pass, covers_cost, view_of};
use super::picture::draw_pictures;
use crate::error::DesignResult;
use crate::ir::Transform2D;
use crate::raster::display_list::{
    Backdrop, BgBlurSpec, DisplayList, PaintCmd, PathData, PathFillRule, Reach,
};
use crate::raster::effects::{CanvasPage, is_upright_glass};
use crate::raster::exact::lattice::{Lattice, PictureAxis};
use crate::raster::layer_bounds::Toucher;

/// Part of a scene unit by which shapes have to overlap.
const SLIVER: f64 = 1e-3;

/// What Figma draws again behind a glass, and the boxes that cut it.
pub(super) struct Redrawn {
    backdrop: Backdrop,
    /// Of the glass, as far as the boxes of the open clips leave it, in the scene.
    seen: PathData,
    /// The same on the canvas, along each axis.
    edges: [[f64; 2]; 2],
    /// The box of a glass that is not upright, in the space of its transform.
    turned: Option<(PathData, Transform2D)>,
    /// Whether the cells beside the box weigh as well; what they hold in a round clip is not known, so such a glass weighs its box alone.
    shows_beyond: bool,
    /// The one colour of all that is below the glass and of what lies beyond its box.
    flats: [Option<[u8; 4]>; 2],
}

impl Redrawn {
    /// `None` where reading the finished canvas is as good or all there is: over one flat colour, and over a page that is not known to be opaque.
    ///
    /// The lattices are for the content of a round clip, which is wanted apart if its own is another one, and for all else; `below` is the command that starts the node of the glass, `glass` its box in pixels of the current frame and `whole` all that its blur reads there.
    pub(super) fn new(
        session: &mut GpuReplaySession<'_>,
        layers: &LayerStack,
        dl: &DisplayList,
        spec: &BgBlurSpec,
        [ground, inside]: [Lattice; 2],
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
        let cell = ground.cell_texels().ceil();
        let margin = 1.0 + (cell + 3.0) / f64::from(ts.m00).min(f64::from(ts.m11));
        let around = [
            seen[0] - margin,
            seen[1] - margin,
            seen[2] + margin,
            seen[3] + margin,
        ];
        let (size, eff_scale) = (session.target_size, session.eff_scale);
        let toucher = |list, area| Toucher::new(list, ts, eff_scale, size, area);
        // Less than any px, so that what only touches the box is left out.
        let box_of = [
            seen[0] + SLIVER,
            seen[1] + SLIVER,
            seen[2] - SLIVER,
            seen[3] - SLIVER,
        ];
        // Beside each side of the box; only what lies there and in the box, too, is ever read of what is beyond.
        let beside = [0, 1, 2, 3].map(|side: usize| {
            let mut strip = around;
            strip[(side + 2) % 4] = seen[side];
            strip
        });
        let mut touchers = [underlay, dl].map(|list| {
            let boxes = [around, box_of, beside[0], beside[1], beside[2], beside[3]];
            boxes.map(|area| toucher(list, area))
        });
        let backdrop = dl.backdrop(
            below,
            around.map(|v| v as f32),
            page,
            ground != inside,
            session.budget,
            |list, cmd, reach| {
                let [area, inner, beside @ ..] = &mut touchers[usize::from(std::ptr::eq(list, dl))];
                match reach {
                    Reach::Area => area.touches(cmd),
                    Reach::Box => {
                        inner.touches(cmd) && beside.iter_mut().any(|side| side.touches(cmd))
                    }
                }
            },
        )?;
        let shows_beyond = ground.per_cell() == 1 && !spec.is_in_round_clip;
        let of_below = match backdrop.inside {
            None => flat_bytes(session, &backdrop.below, whole)?,
            Some(_) => None,
        };
        if of_below.is_some() && !shows_beyond {
            return Ok(None);
        }
        let of_beyond = if shows_beyond {
            flat_bytes(
                session,
                &backdrop.beyond,
                whole.widened([cell as i64 + 1; 2]),
            )?
        } else {
            None
        };
        // Else the outermost px show what lies beyond.
        if of_below.is_some() && of_below == of_beyond {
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
            shows_beyond,
            flats: [of_below, of_beyond],
        }))
    }

    /// The cells that show the blurred backdrop in `seen` of the current frame, and whether they have holes, of which their alpha tells.
    ///
    /// The lattices have the same cells, for the content of a round clip and for all else.
    pub(super) fn blurred(
        &self,
        session: &mut GpuReplaySession<'_>,
        [ground, inside]: [Lattice; 2],
        seen: Region,
    ) -> DesignResult<([PictureAxis; 2], PooledTexture, bool)> {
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
        let [of_below, of_beyond] = self.flats;
        let mut cells = match of_below {
            Some(flat) => flat_cells(session, &axes, flat),
            None => self.pictures(session, &axes, &self.backdrop.below, edges, None),
        };
        if let (Ok(below), Some(list)) = (&cells, &self.backdrop.inside) {
            cells = self.pictures(session, &axes_of(inside), list, edges, Some(below));
        }
        let mut beyond = Ok(None);
        let places = [0, 1].map(|axis: usize| axes[axis].places(self.edges[axis]));
        if self.shows_beyond
            && cells.is_ok()
            && places.iter().any(|axis| PictureAxis::has_edge(axis))
        {
            beyond = match of_beyond {
                Some([0, 0, 0, 0]) => Ok(None),
                Some(flat) => flat_cells(session, &axes, flat).map(Some),
                None => self.uncut(session, &axes, &self.backdrop.beyond).map(Some),
            };
        }
        session.stroke_cache = strokes;
        let (cells, beyond) = (cells?, beyond?);
        if !self.shows_beyond {
            let cells = blur_picture(session, ground, cells, true)?;
            return Ok((axes, cells, true));
        }
        let cells = blur_boxed(session, ground, cells, beyond.as_ref(), &places)?;
        Ok((axes, cells, false))
    }

    /// The cells of a list that no box cuts.
    fn uncut(
        &self,
        session: &mut GpuReplaySession<'_>,
        axes: &[PictureAxis; 2],
        list: &DisplayList,
    ) -> DesignResult<PooledTexture> {
        draw_pictures(session, axes, reads_around(list), None, None, |session| {
            replay_commands(session, list)
        })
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
        draw_pictures(session, axes, reads_around(list), edges, below, |session| {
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

/// Whether a layer in the list blurs what lies around it, too.
fn reads_around(list: &DisplayList) -> bool {
    list.commands.iter().any(|cmd| match cmd {
        PaintCmd::PushPassThroughLayer {
            layer_blur_radius, ..
        } => layer_blur_radius.is_some_and(|radius| radius > 0.0),
        _ => false,
    })
}

/// Cells of one colour, those beside the box of a glass included.
fn flat_cells(
    session: &mut GpuReplaySession<'_>,
    axes: &[PictureAxis; 2],
    flat: [u8; 4],
) -> DesignResult<PooledTexture> {
    let size = axes.each_ref().map(|axis| axis.cells);
    session.charge(covers_cost(1, 0, size))?;
    let cells = session.acquire_frame_color(size)?;
    let [r, g, b, a] = flat.map(|byte| f64::from(byte) / 255.0);
    let clear = wgpu::Color { r, g, b, a };
    drop(begin_cleared_pass(
        &mut session.encoder,
        &view_of(&cells),
        clear,
    ));
    Ok(cells)
}
