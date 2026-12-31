//! What a background blur sees, and its blur: the backdrop, drawn once more as Figma does over a page that is known, or else the open surfaces as they are.

use std::ops::Range;

use tiny_skia::{Pixmap, PremultipliedColorU8};

use super::picture::{Extent, Kept, steps_of};
use super::{PixelRegion, ResolvedBgBlur};
use crate::error::{DesignError, DesignResult};
use crate::ir::{ColorRgba, Transform2D};
use crate::limits::MemoryReservation;
use crate::raster::cpu::compositing::{SeenSurface, SurfaceStack};
use crate::raster::cpu::{CpuTinySkiaBackend, ReplayView};
use crate::raster::display_list::{Backdrop, Cut, DisplayList, PathData, Reach};
use crate::raster::effects::CanvasPage;
use crate::raster::exact::lattice::{
    BlurOptions, BlurredCanvas, CanvasAxis, Lattice, PictureAxis, PictureCells, TilePartSpan,
    TurnedAxes, Wanted,
};
use crate::raster::exact::{PASS_COUNT, over};
use crate::raster::layer_bounds::Toucher;
use crate::raster::paint;

/// Pixels that stand in for a part of the innermost surface, and where they lie in it.
pub(super) type Scratch<'p> = (&'p Pixmap, PixelRegion);

/// Part of a scene unit by which shapes have to overlap.
const SLIVER: f64 = 1e-3;

/// A box that cuts what is drawn, and where it lies.
pub(super) type BoxClip = (PathData, Transform2D);

/// How backdrop commands are selected behind a glass.
#[derive(Debug, Clone, Copy)]
pub(super) enum BackdropSelection {
    /// Even background blur: only shapes overlapping the glass interior count.
    Even,
    /// Progressive background blur: shapes touching the 1-cell border ring or sharp-tile neighborhood count too.
    Progressive { any_sharp: bool },
}

/// What Figma draws again behind a glass, and the boxes that cut it.
pub(super) struct Redrawn {
    pub(super) backdrop: Backdrop,
    /// Of the glass, as far as the boxes of the open clips leave it, on the canvas along each axis.
    pub(super) edges: [[f64; 2]; 2],
    /// The box of a glass that is not upright.
    pub(super) turned: Option<BoxClip>,
    /// Rotated blur axes and box for a turned glass.
    pub(super) turned_axes: Option<TurnedAxes>,
    /// Whether the cells beside the box weigh as well; what they hold beside a turned box is not known, so such a glass weighs its box alone.
    pub(super) shows_beyond: bool,
}

/// The blurred backdrop in the cells of a lattice, for each pass that is drawn.
enum BlurredCells {
    /// Whether the cells have holes, of which their alpha tells.
    Redrawn([PictureAxis; 2], Vec<PictureCells>, bool),
    Canvas([CanvasAxis; 2], BlurredCanvas),
}

impl CpuTinySkiaBackend<'_> {
    pub(super) fn backdrop_blur_bounds(
        &self,
        surfaces: &SurfaceStack<'_>,
        blur: &ResolvedBgBlur,
    ) -> Option<([f64; 4], PixelRegion)> {
        let view = surfaces.view();
        let corner = view.frame.texel();
        let (width, height) = surfaces.size();
        let [left, top] = corner.map(f64::from);
        let own = blur.place.bounds_of(&blur.path);
        let on_canvas = own.map(|[x0, y0, x1, y1]| [x0 + left, y0 + top, x1 + left, y1 + top]);
        let glass = on_canvas.and_then(|glass| surfaces.within_clips(glass))?;
        let [x0, y0, x1, y1] = glass;
        let in_surface = [x0 - left, y0 - top, x1 - left, y1 - top];
        let region = PixelRegion::around(in_surface, (0.0, 0.0), 0, width, height)?;
        let rows = self.surface_rows(view, height);
        let region = region.within_rows(rows)?;
        Some((glass, region))
    }

    /// The stored colours of a glass and the pixels of the innermost surface that they belong to; those without a colour are 0. `None` where the glass shows nothing.
    ///
    /// `below` is the command that starts its node, and it is `in_layer` if it belongs to a layer, open or not.
    pub(super) fn blurred_backdrop(
        &mut self,
        dl: &DisplayList,
        surfaces: &SurfaceStack<'_>,
        scratch: Option<Scratch<'_>>,
        blur: &ResolvedBgBlur,
        (below, in_layer): (usize, bool),
        (glass, region): ([f64; 4], PixelRegion),
    ) -> DesignResult<Option<(PixelRegion, Pixmap, MemoryReservation)>> {
        let view = surfaces.view();
        let corner = view.frame.texel();
        let on_root = |axis: usize, [low, high]: [i64; 2]| {
            corner[axis].saturating_add(low as i32)..corner[axis].saturating_add(high as i32)
        };
        let seen = [
            on_root(0, [region.min_x, region.max_x]),
            on_root(1, [region.min_y, region.max_y]),
        ];

        if let Some(spec) = blur.progressive {
            return self.progressive_blurred_backdrop(
                dl,
                surfaces,
                scratch,
                blur,
                spec,
                (below, in_layer),
                glass,
                region,
                &seen,
            );
        }

        let radius = f64::from(blur.radius) * f64::from(self.eff_scale);
        let turned_axes = if blur.is_upright {
            None
        } else {
            TurnedAxes::from_transform(view.canvas_viewport(), blur.transform, blur.path.bounds)
        };
        let [ground, inside] = match turned_axes {
            Some(turned) => {
                let lat = Lattice::of_turned_glass(self.look.kernel, radius, turned.l1);
                [lat, lat]
            }
            None => {
                let is_straight = blur.is_rect && !in_layer;
                let ground = Lattice::of_glass(self.look.kernel, radius, is_straight, false);
                let inside =
                    Lattice::of_glass(self.look.kernel, radius, is_straight, blur.is_in_round_clip);
                [ground, inside]
            }
        };
        let redrawn = if surfaces.is_in_blur() {
            None
        } else {
            self.redrawn(
                dl,
                view,
                blur,
                glass,
                below,
                [ground, inside],
                turned_axes,
                BackdropSelection::Even,
            )?
        };
        let (cells, _cells_res) = match redrawn {
            Some(redrawn) => self.blur_redrawn(&redrawn, view, [ground, inside], &seen)?,
            None => {
                let Some(held) = seen_surfaces_held(surfaces, scratch) else {
                    return Ok(None);
                };
                let pad = if turned_axes.is_some_and(|t| t.box_uv.is_some()) {
                    3.0 * inside.cell_texels()
                } else {
                    0.0
                };
                let reach_xy = turned_axes.map(|t| t.reach_xy(inside));
                let axes = [0, 1].map(|axis: usize| {
                    let edges = [glass[axis] - pad, glass[axis + 2] + pad];
                    match reach_xy {
                        Some(reach) => CanvasAxis::with_reach(
                            inside,
                            axis,
                            seen[axis].clone(),
                            edges,
                            held[axis].clone(),
                            reach[axis],
                        ),
                        None => CanvasAxis::new(
                            inside,
                            axis,
                            seen[axis].clone(),
                            edges,
                            held[axis].clone(),
                        ),
                    }
                });
                match self.blur_canvas(dl, surfaces, scratch, inside, axes, turned_axes)? {
                    Some(cells) => cells,
                    None => return Ok(None),
                }
            }
        };
        let (mut pixels, res) = self.alloc_pixmap_evicting(region.width(), region.height())?;
        self.show_cells(&cells, &mut pixels, &seen)?;
        Ok(Some((region, pixels, res)))
    }

    /// What Figma draws again; `None` over a page that is not known, and for a turned glass over one that is not opaque, where the canvas is all there is.
    ///
    /// `glass` is the box of what is seen on the canvas. The lattices are for all but the content of a round clip and for that, which is wanted apart if they differ.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn redrawn(
        &self,
        dl: &DisplayList,
        view: ReplayView,
        blur: &ResolvedBgBlur,
        glass: [f64; 4],
        below: usize,
        [ground, inside]: [Lattice; 2],
        turned_axes: Option<TurnedAxes>,
        selection: BackdropSelection,
    ) -> DesignResult<Option<Redrawn>> {
        let (underlay, behind) = match dl.underlay.as_deref() {
            Some(underlay) => {
                let Some(behind) = CanvasPage::behind_glass(underlay, blur.is_upright) else {
                    return Ok(None);
                };
                (Some(underlay), behind)
            }
            None if !blur.is_upright && dl.page_origin.is_some() => {
                let Some(page) = dl
                    .background
                    .filter(|c| paint::background_bytes(Some(*c))[3] == 255)
                else {
                    return Ok(None);
                };
                (None, Some(ColorRgba { a: 1.0, ..page }))
            }
            None => return Ok(None),
        };
        let ts = view.canvas_viewport();
        if ts.m01 != 0.0 || ts.m10 != 0.0 || ts.m00 <= 0.0 || ts.m11 <= 0.0 {
            return Ok(None);
        }
        let seen: [f64; 4] = std::array::from_fn(|at| {
            let (scale, shift) = [(ts.m00, ts.m02), (ts.m11, ts.m12)][at % 2];
            (glass[at] - f64::from(shift)) / f64::from(scale)
        });
        // Edges may move to the grid of the picture, and a cell at the edge may hold what lies beside the glass.
        let cell = ground.cell_texels().ceil();
        let border_cells = if turned_axes.is_some() { 3.0 } else { 1.0 };
        let margin = 1.0 + (cell * border_cells + 3.0) / f64::from(ts.m00).min(f64::from(ts.m11));
        let [x0, y0, x1, y1] = seen;
        let around = [x0 - margin, y0 - margin, x1 + margin, y1 + margin];
        let [_, _, width, height] = dl.crop_bounds;
        let size = [width, height].map(|side| (side * self.eff_scale).ceil().max(1.0) as u32);
        let ink = blur.ink.map_or(seen, |ink| ink.map(f64::from));
        let is_progressive = matches!(selection, BackdropSelection::Progressive { .. });
        let box_of = match selection {
            // Less than any px, so that what only touches the box is left out for even background blur.
            BackdropSelection::Even => [
                x0.max(ink[0]) + SLIVER,
                y0.max(ink[1]) + SLIVER,
                x1.min(ink[2]) - SLIVER,
                y1.min(ink[3]) - SLIVER,
            ],
            BackdropSelection::Progressive { any_sharp: true } => {
                let [px, py] = [2.0 / f64::from(ts.m00), 2.0 / f64::from(ts.m11)];
                [x0 - px, y0 - py, x1 + px, y1 + py]
            }
            BackdropSelection::Progressive { any_sharp: false } => [
                x0.max(ink[0]),
                y0.max(ink[1]),
                x1.min(ink[2]),
                y1.min(ink[3]),
            ],
        };
        // Beside each side of the box; for progressive blur any shape touching these strips supplies border cells.
        let beside = [0, 1, 2, 3].map(|side: usize| {
            let mut strip = around;
            strip[(side + 2) % 4] = seen[side];
            strip
        });
        let boxes = [box_of, beside[0], beside[1], beside[2], beside[3]];
        let toucher =
            |list, area| Toucher::new(list, ts, (self.eff_scale, self.look.kernel), size, area);
        let mut dl_touchers = boxes.map(|area| toucher(dl, area));
        let mut ul_touchers = underlay.map(|ul| boxes.map(|area| toucher(ul, area)));
        let cut = blur.is_in_round_clip.then(|| {
            let has_ground = underlay.is_some_and(|list| !list.commands.is_empty());
            let gap = [ts.m00, ts.m11].map(|scale| inside.texel() / f64::from(scale));
            let is_tie = glass.map(|edge| inside.ties_at(edge));
            Cut::around(seen, gap, is_tie, blur.clip_shadow, has_ground)
        });
        let backdrop = dl.backdrop(
            below,
            around.map(|v| v as f32),
            behind,
            (ground != inside, cut),
            &self.budget,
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
        let has_uv_box = turned_axes.is_some_and(|t| t.box_uv.is_some());
        let own_box = (PathData::rect(blur.path.bounds), blur.transform);
        Ok(Some(Redrawn {
            backdrop,
            edges: [[glass[0], glass[2]], [glass[1], glass[3]]],
            turned: (!blur.is_upright && !has_uv_box).then_some(own_box),
            turned_axes,
            shows_beyond: blur.is_upright,
        }))
    }

    /// The blurred cells of what is drawn again. The lattices have the same cells, for the content of a round clip and for all else.
    fn blur_redrawn(
        &mut self,
        redrawn: &Redrawn,
        view: ReplayView,
        [ground, inside]: [Lattice; 2],
        seen: &[Range<i32>; 2],
    ) -> DesignResult<(BlurredCells, MemoryReservation)> {
        let reach_xy = redrawn.turned_axes.map(|t| t.reach_xy(ground));
        let axes_of = |lattice: Lattice| {
            [0, 1].map(|axis: usize| match reach_xy {
                Some(reach) => {
                    PictureAxis::with_reach(lattice, axis, seen[axis].clone(), reach[axis])
                }
                None => PictureAxis::new(lattice, axis, seen[axis].clone()),
            })
        };
        let axes = axes_of(ground);
        let edges = redrawn.edges;
        let wanted = if redrawn.turned_axes.is_some_and(|t| t.box_uv.is_some()) {
            let pad = 3.0 * ground.cell_texels();
            Wanted::Within(edges.map(|[lo, hi]| [lo - pad, hi + pad]))
        } else {
            Wanted::Within(edges)
        };
        let clip = redrawn.turned.as_ref();
        let need_places = redrawn.turned_axes.is_none() && redrawn.shows_beyond;
        let is_beside_shown = need_places && PictureAxis::shows_beside(&axes, edges);
        let has_beyond = is_beside_shown && !redrawn.backdrop.beyond.commands.is_empty();
        let pass_count = self.passes.range().len();
        let cell_bytes =
            PictureCells::cell_bytes(&axes).ok_or_else(|| self.budget_overflow_err())?;
        let out_bytes = pass_count
            .checked_mul(cell_bytes)
            .ok_or_else(|| self.budget_overflow_err())?;
        let out_res = self.try_reserve_evicting(out_bytes)?;
        let _turned_res = if pass_count == 0 {
            None
        } else if let Some(turned) = redrawn.turned_axes {
            let size = axes.each_ref().map(|a| a.cells);
            let staging = turned
                .staging_bytes(ground, size)
                .ok_or_else(|| self.budget_overflow_err())?;
            let spans = axes[0]
                .parts
                .len()
                .checked_add(axes[1].parts.len())
                .and_then(|n| n.checked_mul(size_of::<TilePartSpan>()))
                .ok_or_else(|| self.budget_overflow_err())?;
            // Peak live tables: up to (pass_count - 1) completed in `blurred` + 2 active (source + pass1, or pass1 + out).
            let work_bytes = cell_bytes
                .checked_add(staging)
                .and_then(|b| b.checked_add(spans))
                .ok_or_else(|| self.budget_overflow_err())?;
            Some(self.try_reserve_evicting(work_bytes)?)
        } else {
            let places_bytes = if need_places {
                (axes[0].cells as usize)
                    .checked_add(axes[1].cells as usize)
                    .and_then(|n| n.checked_mul(size_of::<[i32; PASS_COUNT]>()))
                    .ok_or_else(|| self.budget_overflow_err())?
            } else {
                0
            };
            Some(self.try_reserve_evicting(places_bytes)?)
        };
        let size = axes.each_ref().map(|axis| axis.cells as usize);
        let places =
            need_places.then(|| [0, 1].map(|axis: usize| axes[axis].places(redrawn.edges[axis])));
        let mut blurred = Vec::with_capacity(pass_count);
        for pass in self.passes.range() {
            let kept = Kept {
                wanted,
                below: None,
            };
            let below = &redrawn.backdrop.below;
            let mut cells = self.backdrop_cells(clip, below, &axes, (view, pass), kept)?;
            if let Some(list) = &redrawn.backdrop.inside {
                let _inside_res = self.try_reserve_evicting(cell_bytes)?;
                let kept = Kept {
                    wanted,
                    below: Some(&cells),
                };
                cells = self.backdrop_cells(clip, list, &axes_of(inside), (view, pass), kept)?;
            }
            if let Some(turned) = redrawn.turned_axes {
                blurred.push(cells.blurred_turned(ground, &axes, &turned, pass, self.rounding));
                continue;
            }
            let Some(places) = places.as_ref() else {
                let (blur_opts, _blur_res) = self.reserve_blur_work(size, ground, true)?;
                blurred.push(cells.blurred_with(
                    ground,
                    steps_of(&axes),
                    true,
                    self.rounding,
                    blur_opts,
                ));
                continue;
            };
            let (beyond, _beyond_res) = if has_beyond {
                let res = self.try_reserve_evicting(cell_bytes)?;
                let kept = Kept {
                    wanted: Wanted::Beside(edges),
                    below: None,
                };
                let list = &redrawn.backdrop.beyond;
                (
                    Some(self.backdrop_cells(None, list, &axes_of(inside), (view, pass), kept)?),
                    Some(res),
                )
            } else {
                (None, None)
            };
            let (blur_opts, _blur_res) = self.reserve_blur_work(size, ground, false)?;
            blurred.push(cells.boxed_with(
                ground,
                beyond.as_ref(),
                places,
                steps_of(&axes),
                pass,
                self.rounding,
                blur_opts,
            ));
        }
        let has_holes = match redrawn.turned_axes {
            Some(turned) => turned.box_uv.is_none(),
            None => !redrawn.shows_beyond,
        };
        Ok((BlurredCells::Redrawn(axes, blurred, has_holes), out_res))
    }

    /// The cells of one list that are wanted, drawn within the box of a glass that is turned.
    fn backdrop_cells(
        &mut self,
        clip: Option<&BoxClip>,
        list: &DisplayList,
        axes: &[PictureAxis; 2],
        at: (ReplayView, usize),
        kept: Kept<'_>,
    ) -> DesignResult<PictureCells> {
        let mut cells = PictureCells::empty(axes);
        self.backdrop_cells_into(&mut cells, clip, list, axes, at, kept)?;
        Ok(cells)
    }

    pub(super) fn backdrop_cells_into(
        &mut self,
        cells: &mut PictureCells,
        clip: Option<&BoxClip>,
        list: &DisplayList,
        axes: &[PictureAxis; 2],
        at: (ReplayView, usize),
        kept: Kept<'_>,
    ) -> DesignResult<()> {
        // The keys of these are the indices of the commands and Booleans of one list.
        let strokes = std::mem::take(&mut self.stroke_cache);
        let stroke_bytes = std::mem::take(&mut self.stroke_cache_bytes);
        let boolean = self.boolean_cache.take();
        let res = self.draw_pictures_into(
            cells,
            axes,
            at,
            Extent::Read,
            kept,
            &mut |backend, picture, view| backend.replay_in_box(list, clip, picture, view),
        );
        (self.stroke_cache, self.stroke_cache_bytes) = (strokes, stroke_bytes);
        self.boolean_cache = boolean;
        res
    }

    /// The blurred canvas as it is; `None` if the glass sees nothing of it.
    fn blur_canvas(
        &mut self,
        dl: &DisplayList,
        surfaces: &SurfaceStack<'_>,
        scratch: Option<Scratch<'_>>,
        lattice: Lattice,
        axes: [CanvasAxis; 2],
        turned_axes: Option<TurnedAxes>,
    ) -> DesignResult<Option<(BlurredCells, MemoryReservation)>> {
        if axes.iter().any(|axis| axis.read.is_empty()) {
            return Ok(None);
        }
        let view = surfaces.view();
        let corner = view.frame.texel();
        let along = |axis: usize| {
            [axes[axis].read.start, axes[axis].read.end]
                .map(|at| i64::from(at) - i64::from(corner[axis]))
        };
        let ([min_x, max_x], [min_y, max_y]) = (along(0), along(1));
        let region = PixelRegion {
            min_x,
            min_y,
            max_x,
            max_y,
        };
        let (underlay, page) = if surfaces.is_in_blur() {
            (None, CanvasPage::Translucent)
        } else {
            let underlay = dl.underlay.as_deref();
            (underlay, CanvasPage::of(underlay))
        };
        let (left, top) = region.origin();
        let view = view.shifted(left, top);
        let (x, y) = view.roi_offset;
        let mut seen = surfaces.seen_surfaces();
        if let (Some(innermost), Some((pixels, part))) = (seen.last_mut(), scratch) {
            innermost.pixels = pixels;
            innermost.origin[0] += part.min_x;
            innermost.origin[1] += part.min_y;
        }
        let size = [region.width(), region.height()];
        let layers = Layers::new(&seen, [x as i64, y as i64], size)?;
        let (mut pixels, _res) = self.ground(underlay, view, size)?;
        for (y, row) in rows(&mut pixels, size[0] as usize) {
            layers.lay_over(row, y);
        }
        let retained_bytes = BlurredCanvas::retained_bytes(axes.each_ref())
            .ok_or_else(|| self.budget_overflow_err())?;
        let retained_res = self.try_reserve_evicting(retained_bytes)?;
        let is_opaque = page.is_weighed_by_alpha();
        let (blur_opts, _work_res) = match turned_axes {
            Some(turned) => {
                let total_bytes = BlurredCanvas::turned_bytes(axes.each_ref(), &turned, lattice)
                    .ok_or_else(|| self.budget_overflow_err())?;
                let res = self.try_reserve_evicting(total_bytes.saturating_sub(retained_bytes))?;
                (BlurOptions::SINGLE, res)
            }
            None => {
                let size = axes.each_ref().map(|axis| axis.samples.len());
                self.reserve_blur_work(size, lattice, is_opaque)?
            }
        };
        let corner = view.frame.texel();
        let data = pixels.data().as_chunks::<4>().0;
        let samples = (self.passes.range(), self.rounding);
        let read_texel = |x: i32, y: i32| {
            let [x, y] = [x - corner[0], y - corner[1]].map(|at| at as usize);
            data[y * size[0] as usize + x]
        };
        let blurred = match turned_axes {
            Some(turned) => BlurredCanvas::from_turned(
                lattice,
                axes.each_ref(),
                &turned,
                is_opaque,
                samples,
                read_texel,
            ),
            None => BlurredCanvas::new_with(
                lattice,
                axes.each_ref(),
                is_opaque,
                samples,
                blur_opts,
                read_texel,
            ),
        };
        Ok(Some((BlurredCells::Canvas(axes, blurred), retained_res)))
    }

    /// Stores what the texels `seen` of the canvas interpolate between the cells.
    fn show_cells(
        &mut self,
        cells: &BlurredCells,
        pixels: &mut Pixmap,
        [columns, lines]: &[Range<i32>; 2],
    ) -> DesignResult<()> {
        let corner = [columns.start, lines.start];
        let out = pixels.data_mut().as_chunks_mut::<4>().0;
        match cells {
            BlurredCells::Redrawn(axes, tables, has_holes) => {
                let tables: Vec<_> = tables.iter().collect();
                let holes = has_holes.then_some(weighed as fn(_) -> _);
                self.show_tables(&tables, steps_of(axes), corner, holes, out)
            }
            BlurredCells::Canvas(axes, blurred) => {
                let tables: Vec<_> = self.passes.range().map(|at| blurred.table(at)).collect();
                let steps = axes.each_ref().map(|axis| axis.steps.as_slice());
                let holes = blurred
                    .is_opaque()
                    .then_some(divided_by_alpha as fn(_) -> _);
                self.show_tables(&tables, steps, corner, holes, out)
            }
        }
    }

    /// A surface at `view` that shows the page behind the export and nothing else.
    pub(super) fn ground(
        &mut self,
        underlay: Option<&DisplayList>,
        view: ReplayView,
        [width, height]: [u32; 2],
    ) -> DesignResult<(Pixmap, MemoryReservation)> {
        let (mut ground, res) = self.alloc_pixmap_evicting(width, height)?;
        if let Some(underlay) = underlay {
            paint::fill_background(&mut ground, underlay.background);
            self.replay_underlay(underlay, &mut ground, view)?;
        }
        Ok((ground, res))
    }
}

/// A colour of cells whose alpha says what they weigh: those without weight are left out, and all others are opaque.
pub(super) fn weighed(color: [f32; 4]) -> [f32; 4] {
    let alpha = color[3];
    if alpha <= 0.0 || alpha >= 1.0 {
        return color;
    }
    color.map(|channel| channel.min(alpha) / alpha)
}

/// The same for a canvas that was read as it is.
fn divided_by_alpha(color: [f32; 4]) -> [f32; 4] {
    let alpha = color[3];
    if alpha <= 0.0 || alpha >= 1.0 {
        return color;
    }
    color.map(|channel| channel / alpha)
}

/// Whole-canvas texel box held by every open surface in `seen_surfaces` (with `scratch` applied); mirrors GPU `canvas_area`.
pub(super) fn seen_surfaces_held(
    surfaces: &SurfaceStack<'_>,
    scratch: Option<Scratch<'_>>,
) -> Option<[Range<i32>; 2]> {
    let view = surfaces.view();
    let corner = view.frame.texel();
    let (rx, ry) = view.roi_offset;
    let roi = [rx as i64, ry as i64];
    let mut seen = surfaces.seen_surfaces();
    if let (Some(innermost), Some((pixels, part))) = (seen.last_mut(), scratch) {
        innermost.pixels = pixels;
        innermost.origin[0] += part.min_x;
        innermost.origin[1] += part.min_y;
    }
    let mut lo = [i64::MIN; 2];
    let mut hi = [i64::MAX; 2];
    for surface in &seen {
        let size = [
            i64::from(surface.pixels.width()),
            i64::from(surface.pixels.height()),
        ];
        for axis in 0..2 {
            lo[axis] = lo[axis].max(surface.origin[axis]);
            hi[axis] = hi[axis].min(surface.origin[axis] + size[axis]);
        }
    }
    if lo[0] >= hi[0] || lo[1] >= hi[1] {
        return None;
    }
    Some([0, 1].map(|axis: usize| {
        let start = corner[axis].saturating_add((lo[axis] - roi[axis]) as i32);
        let end = corner[axis].saturating_add((hi[axis] - roi[axis]) as i32);
        start..end
    }))
}

pub(super) fn rows(
    canvas: &mut Pixmap,
    width: usize,
) -> impl Iterator<Item = (usize, &mut [PremultipliedColorU8])> {
    canvas.pixels_mut().chunks_exact_mut(width).enumerate()
}

/// The open surfaces where a canvas lies in them.
pub(super) struct Layers<'s> {
    surfaces: Vec<(&'s [PremultipliedColorU8], Window)>,
}

impl<'s> Layers<'s> {
    /// `at` is the corner of the canvas on the root.
    pub(super) fn new(
        seen: &[SeenSurface<'s>],
        at: [i64; 2],
        size: [u32; 2],
    ) -> DesignResult<Self> {
        let mut surfaces = Vec::new();
        for surface in seen {
            let pixels = surface.pixels;
            let outer = [pixels.width(), pixels.height()];
            let window = Window::new(outer, surface.origin, at, size)?;
            surfaces.push((pixels.pixels(), window));
        }
        Ok(Self { surfaces })
    }

    /// Joins the surfaces with row `y` of the canvas.
    pub(super) fn lay_over(&self, row: &mut [PremultipliedColorU8], y: usize) {
        for (pixels, window) in &self.surfaces {
            for (px, above) in row.iter_mut().zip(window.row(pixels, y)) {
                *px = joined(*above, *px);
            }
        }
    }
}

/// Where a canvas lies in a surface that holds all of it.
#[derive(Debug, Clone, Copy)]
struct Window {
    first: usize,
    stride: usize,
}

impl Window {
    /// `at` and `origin` are the corners of the canvas and the surface on the root.
    fn new(
        [width, height]: [u32; 2],
        origin: [i64; 2],
        at: [i64; 2],
        size: [u32; 2],
    ) -> DesignResult<Self> {
        let [x, y] = [at[0] - origin[0], at[1] - origin[1]];
        let fits = x >= 0
            && y >= 0
            && x + i64::from(size[0]) <= i64::from(width)
            && y + i64::from(size[1]) <= i64::from(height);
        if !fits {
            let message = "a layer lies outside of the one below it";
            return Err(DesignError::Internal(message.to_owned()));
        }
        Ok(Self {
            first: y as usize * width as usize + x as usize,
            stride: width as usize,
        })
    }

    /// Row `y` of the canvas and what follows it.
    fn row<T>(self, data: &[T], y: usize) -> &[T] {
        &data[self.first + y * self.stride..]
    }
}

/// S2, with rgb within alpha again, which dither exceeds and tiny-skia's type refuses.
fn joined(above: PremultipliedColorU8, below: PremultipliedColorU8) -> PremultipliedColorU8 {
    let bytes = |px: PremultipliedColorU8| [px.red(), px.green(), px.blue(), px.alpha()];
    let [r, g, b, a] = over(bytes(above), bytes(below));
    let [r, g, b] = [r, g, b].map(|channel| channel.min(a));
    PremultipliedColorU8::from_rgba(r, g, b, a).unwrap_or(PremultipliedColorU8::TRANSPARENT)
}

pub(super) fn scale_premul(px: PremultipliedColorU8, cov: u8) -> PremultipliedColorU8 {
    if cov == 255 {
        return px;
    }
    let scaled = |v: u8| ((u16::from(v) * u16::from(cov) + 127) / 255) as u8;
    let [r, g, b, a] = [px.red(), px.green(), px.blue(), px.alpha()].map(scaled);
    let [r, g, b] = [r, g, b].map(|channel| channel.min(a));
    PremultipliedColorU8::from_rgba(r, g, b, a).unwrap_or(PremultipliedColorU8::TRANSPARENT)
}
