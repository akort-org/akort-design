//! The backdrop of a glass, drawn once more into the pictures of `exact::lattice` as Figma does.

use std::sync::Arc;

use super::super::device::PooledTexture;
use super::super::replay::{path_data, replay_core};
use super::super::replay_state::GpuReplaySession;
use super::LayerStack;
use super::canvas::flat_bytes;
use super::glass::{blur_boxed, blur_picture};
use super::passes::{Region, begin_cleared_pass, covers_cost, view_of};
use super::picture::{Held, PictureWindow, draw_pictures};
use super::turned_glass::blur_turned;
use crate::error::DesignResult;
use crate::ir::{ColorRgba, Transform2D};
use crate::raster::display_list::{
    Backdrop, BgBlurSpec, Cut, DisplayList, PathData, PathFillRule, Reach,
};
use crate::raster::effects::{CanvasPage, is_upright_glass};
use crate::raster::exact::lattice::{Lattice, PictureAxis, TurnedAxes, Wanted};
use crate::raster::layer_bounds::Toucher;
use crate::raster::paint;

/// Part of a scene unit by which shapes have to overlap.
const SLIVER: f64 = 1e-3;

/// How backdrop commands are selected behind a glass.
#[derive(Debug, Clone, Copy)]
enum BackdropSelection {
    Even,
    Progressive { any_sharp: bool },
}

/// What Figma draws again behind a glass, and the boxes that cut it.
pub(super) struct Redrawn {
    pub(super) backdrop: Backdrop,
    /// Of the glass, as far as the boxes of the open clips leave it, on the canvas along each axis.
    pub(super) edges: [[f64; 2]; 2],
    /// The box of a glass that is not upright, in the space of its transform.
    pub(super) turned: Option<(PathData, Transform2D)>,
    /// Rotated blur axes and box for a turned glass.
    pub(super) turned_axes: Option<TurnedAxes>,
    /// Whether the cells beside the box weigh as well; what they hold beside a turned box is not known, so such a glass weighs its box alone.
    pub(super) shows_beyond: bool,
    /// The one colour of all that is below the glass and of what lies beyond its box.
    pub(super) flats: [Option<[u8; 4]>; 2],
}

impl Redrawn {
    /// `None` where reading the finished canvas is as good or all there is: over one flat opaque colour, over a page that is not known, and for a turned glass over one that is not opaque.
    ///
    /// The lattices are for the content of a round clip, which is wanted apart if its own is another one, and for all else; `below` is the command that starts the node of the glass, `glass` its box in pixels of the current frame and `whole` all that its blur reads there.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        session: &mut GpuReplaySession<'_>,
        layers: &LayerStack,
        dl: &DisplayList,
        spec: &BgBlurSpec,
        lattices: [Lattice; 2],
        turned_axes: Option<TurnedAxes>,
        below: usize,
        bounds: ([f64; 4], Region),
    ) -> DesignResult<Option<Self>> {
        Self::build(
            session,
            layers,
            dl,
            spec,
            lattices,
            turned_axes,
            below,
            bounds,
            BackdropSelection::Even,
        )
    }

    /// Backdrop selection for progressive background blur, including shapes touching border cells or sharp-tile samples.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_progressive(
        session: &mut GpuReplaySession<'_>,
        layers: &LayerStack,
        dl: &DisplayList,
        spec: &BgBlurSpec,
        lattices: [Lattice; 2],
        below: usize,
        bounds: ([f64; 4], Region),
        any_sharp: bool,
    ) -> DesignResult<Option<Self>> {
        Self::build(
            session,
            layers,
            dl,
            spec,
            lattices,
            None,
            below,
            bounds,
            BackdropSelection::Progressive { any_sharp },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        session: &mut GpuReplaySession<'_>,
        layers: &LayerStack,
        dl: &DisplayList,
        spec: &BgBlurSpec,
        [ground, inside]: [Lattice; 2],
        turned_axes: Option<TurnedAxes>,
        below: usize,
        (glass, whole): ([f64; 4], Region),
        selection: BackdropSelection,
    ) -> DesignResult<Option<Self>> {
        let is_upright = is_upright_glass(spec.transform);
        let (underlay, behind) = match layers.page(dl) {
            (Some(underlay), _) => {
                let Some(behind) = CanvasPage::behind_glass(underlay, is_upright) else {
                    return Ok(None);
                };
                (Some(underlay), behind)
            }
            (None, _) if !is_upright && !layers.is_blurred() && dl.page_origin.is_some() => {
                let Some(page) = dl
                    .background
                    .filter(|c| paint::background_bytes(Some(*c))[3] == 255)
                else {
                    return Ok(None);
                };
                (None, Some(ColorRgba { a: 1.0, ..page }))
            }
            (None, _) => return Ok(None),
        };
        let ts = session.viewport_ts;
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
        let border_cells = if turned_axes.is_some() { 3.0 } else { 1.0 };
        let margin = 1.0 + (cell * border_cells + 3.0) / f64::from(ts.m00).min(f64::from(ts.m11));
        let around = [
            seen[0] - margin,
            seen[1] - margin,
            seen[2] + margin,
            seen[3] + margin,
        ];
        let (size, blur_scale) = (
            session.target_size,
            (session.eff_scale, session.look.kernel),
        );
        let toucher = |list, area| Toucher::new(list, ts, blur_scale, size, area);
        let ink = spec.ink.map_or(seen, |ink| ink.map(f64::from));
        let is_progressive = matches!(selection, BackdropSelection::Progressive { .. });
        let has_sharp = matches!(
            selection,
            BackdropSelection::Progressive { any_sharp: true }
        );
        let box_of = match selection {
            // Less than any px, so that what only touches the box is left out for even background blur.
            BackdropSelection::Even => [
                seen[0].max(ink[0]) + SLIVER,
                seen[1].max(ink[1]) + SLIVER,
                seen[2].min(ink[2]) - SLIVER,
                seen[3].min(ink[3]) - SLIVER,
            ],
            BackdropSelection::Progressive { any_sharp: true } => {
                let [px, py] = [2.0 / f64::from(ts.m00), 2.0 / f64::from(ts.m11)];
                [seen[0] - px, seen[1] - py, seen[2] + px, seen[3] + py]
            }
            BackdropSelection::Progressive { any_sharp: false } => [
                seen[0].max(ink[0]),
                seen[1].max(ink[1]),
                seen[2].min(ink[2]),
                seen[3].min(ink[3]),
            ],
        };
        // Beside each side of the box; for progressive blur any shape touching these strips supplies border cells.
        let beside = [0, 1, 2, 3].map(|side: usize| {
            let mut strip = around;
            strip[(side + 2) % 4] = seen[side];
            strip
        });
        let boxes = [box_of, beside[0], beside[1], beside[2], beside[3]];
        let mut dl_touchers = boxes.map(|area| toucher(dl, area));
        let mut ul_touchers = underlay.map(|ul| boxes.map(|area| toucher(ul, area)));
        // Read from the glasses of carbon 57561:3504, which leave nothing beyond the cut, and of the dialogs of sds. Their sides are all ties, and black is more frequent there. Open: Figma changes between black and clear along some of them, and above the glasses of 522:11573 and 522:11608 it is clear.
        let cut = spec.is_in_round_clip.then(|| {
            let [x, y] = [ts.m00, ts.m11].map(|scale| inside.texel() / f64::from(scale));
            let bounds = [seen[0] - x, seen[1] - y, seen[2] + x, seen[3] + y];
            Cut {
                bounds: bounds.map(|v| v as f32),
                is_black: [0, 1, 2, 3]
                    .map(|at: usize| glass[at] + origin[at % 2])
                    .map(|edge| inside.ties_at(edge)),
            }
        });
        let backdrop = dl.backdrop(
            below,
            around.map(|v| v as f32),
            behind,
            (ground != inside, cut),
            session.budget,
            |list, cmd, reach| {
                let active = if std::ptr::eq(list, dl) {
                    &mut dl_touchers
                } else {
                    match ul_touchers.as_mut() {
                        Some(ul) => ul,
                        None => return false,
                    }
                };
                let [inner, beside @ ..] = active;
                if is_progressive {
                    match reach {
                        Reach::Box => inner.touches(cmd),
                        Reach::Edge => beside.iter_mut().any(|side| side.touches(cmd)),
                    }
                } else {
                    inner.touches(cmd)
                        && (reach == Reach::Box || beside.iter_mut().any(|side| side.touches(cmd)))
                }
            },
        )?;
        let shows_beyond = is_upright;
        let below_region = if has_sharp {
            whole.widened([1, 1])
        } else {
            whole
        };
        let of_below = match backdrop.inside {
            None => flat_bytes(session, &backdrop.below, below_region)?,
            Some(_) => None,
        };
        let has_uv_box = turned_axes.is_some_and(|t| t.box_uv.is_some());
        if of_below.is_some() && !shows_beyond && !has_uv_box {
            return Ok(None);
        }
        let of_beyond = if shows_beyond && cut.is_none() {
            flat_bytes(
                session,
                &backdrop.beyond,
                whole.widened([cell as i64 + 1; 2]),
            )?
        } else {
            None
        };
        // Else the outermost px show what lies beyond, or the page shines through the canvas and not here.
        if of_below == of_beyond && of_below.is_some_and(|color| color[3] == 255) {
            return Ok(None);
        }
        let turned = if is_upright || has_uv_box {
            None
        } else {
            let own_box = PathData::rect(path_data(dl, spec.path)?.bounds);
            Some((own_box, spec.transform))
        };
        Ok(Some(Self {
            backdrop,
            edges: [0, 1].map(|axis: usize| [axis, axis + 2].map(|at| glass[at] + origin[axis])),
            turned,
            turned_axes,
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
        let reach_xy = self.turned_axes.map(|t| t.reach_xy(ground));
        let axes_of = |lattice: Lattice| {
            [0, 1].map(|axis: usize| {
                let on_root = |at: i64| at as i32 + origin[axis];
                let seen = on_root(seen.min[axis])..on_root(seen.max[axis]);
                match reach_xy {
                    Some(reach) => PictureAxis::with_reach(lattice, axis, seen, reach[axis]),
                    None => PictureAxis::new(lattice, axis, seen),
                }
            })
        };
        let wanted = self.picture_wanted(ground);
        // Its keys are the indices of the commands of one list.
        let strokes = std::mem::take(&mut session.stroke_cache);
        let axes = axes_of(ground);
        let [of_below, of_beyond] = self.flats;
        let mut cells = match of_below {
            Some(flat) => flat_cells(session, &axes, flat),
            None => self.pictures(session, &axes, &self.backdrop.below, wanted, None),
        };
        if let (Ok(below), Some(list)) = (&cells, &self.backdrop.inside) {
            cells = self.pictures(session, &axes_of(inside), list, wanted, Some(below));
        }
        let mut beyond = Ok(None);
        let places = [0, 1].map(|axis: usize| axes[axis].places(self.edges[axis]));
        if self.shows_beyond && cells.is_ok() && PictureAxis::shows_beside(&axes, self.edges) {
            beyond = match of_beyond {
                Some([0, 0, 0, 0]) => Ok(None),
                Some(flat) => flat_cells(session, &axes, flat).map(Some),
                None => self
                    .uncut(session, &axes_of(inside), &self.backdrop.beyond)
                    .map(Some),
            };
        }
        session.stroke_cache = strokes;
        let (cells, beyond) = (cells?, beyond?);
        if let Some(turned) = self.turned_axes {
            let cells = blur_turned(session, ground, &axes, cells, &turned)?;
            return Ok((axes, cells, turned.box_uv.is_none()));
        }
        if !self.shows_beyond {
            let cells = blur_picture(session, ground, cells, true)?;
            return Ok((axes, cells, true));
        }
        let cells = blur_boxed(session, ground, cells, beyond.as_ref(), &places)?;
        Ok((axes, cells, false))
    }

    fn picture_wanted(&self, lattice: Lattice) -> Wanted {
        if self.turned_axes.is_some_and(|t| t.box_uv.is_some()) {
            let pad = 3.0 * lattice.cell_texels();
            let expanded = self.edges.map(|[lo, hi]| [lo - pad, hi + pad]);
            Wanted::Within(expanded)
        } else {
            Wanted::Within(self.edges)
        }
    }

    /// The cells of a list beside the box of the glass, which does not cut it.
    fn uncut(
        &self,
        session: &mut GpuReplaySession<'_>,
        axes: &[PictureAxis; 2],
        list: &DisplayList,
    ) -> DesignResult<PooledTexture> {
        let held = Held::Needed(list);
        let wanted = Wanted::Beside(self.edges);
        draw_pictures(session, axes, held, wanted, None, |session, window| {
            replay_core(session, list, window.core, window.frames)
        })
    }

    /// The cells of one of the lists over those `below`, of which the box of the glass leaves whole ones.
    fn pictures(
        &self,
        session: &mut GpuReplaySession<'_>,
        axes: &[PictureAxis; 2],
        list: &DisplayList,
        wanted: Wanted,
        below: Option<&PooledTexture>,
    ) -> DesignResult<PooledTexture> {
        let held = Held::Needed(list);
        draw_pictures(session, axes, held, wanted, below, |session, window| {
            self.draw(session, list, window)
        })
    }

    /// Draws a list, within the box of a glass that is turned.
    pub(super) fn draw(
        &self,
        session: &mut GpuReplaySession<'_>,
        list: &DisplayList,
        window: PictureWindow<'_>,
    ) -> DesignResult<()> {
        let Some((path, transform)) = &self.turned else {
            return replay_core(session, list, window.core, window.frames);
        };
        let canvas_ts = session.canvas_ts(*transform)?;
        let flat = session.flatten(path, PathFillRule::NonZero, &canvas_ts)?;
        session.push_clip(Arc::new(flat), false)?;
        replay_core(session, list, window.core, window.frames)?;
        session.pop_clip()
    }
}

/// Cells of one colour, those beside the box of a glass included.
pub(super) fn flat_cells(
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
