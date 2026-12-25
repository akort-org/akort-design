//! What a background blur sees, and its blur: the backdrop, drawn once more as Figma does over a page that is known, or else the open surfaces as they are.

use std::ops::Range;

use tiny_skia::{Pixmap, PremultipliedColorU8};

use super::picture::{Extent, Kept};
use super::{PixelRegion, ResolvedBgBlur};
use crate::error::{DesignError, DesignResult};
use crate::ir::Transform2D;
use crate::limits::MemoryReservation;
use crate::raster::cpu::compositing::{SeenSurface, SurfaceStack};
use crate::raster::cpu::{CpuTinySkiaBackend, ReplayView};
use crate::raster::display_list::{Backdrop, DisplayList, PaintCmd, PathData, Reach};
use crate::raster::effects::{CanvasPage, blur_reach, clamp_effect_sigma};
use crate::raster::exact::lattice::{
    BlurredCanvas, CanvasAxis, CanvasStep, Lattice, PictureAxis, PictureCells,
};
use crate::raster::exact::noise::NoiseTile;
use crate::raster::exact::{dithered, over, store};
use crate::raster::halo::{BACKDROP_FILL_DOUBLINGS, BACKDROP_FILL_RADIUS};
use crate::raster::layer_bounds::Toucher;
use crate::raster::paint;
use crate::raster::surface::source_over_premul;

/// Pixels that stand in for a part of the innermost surface, and where they lie in it.
pub(super) type Scratch<'p> = (&'p Pixmap, PixelRegion);

/// Part of a scene unit by which shapes have to overlap.
const SLIVER: f64 = 1e-3;

/// A box that cuts what is drawn, and where it lies.
type BoxClip = (PathData, Transform2D);

/// What Figma draws again behind a glass, and the boxes that cut it.
struct Redrawn {
    backdrop: Backdrop,
    /// Of the glass, as far as the boxes of the open clips leave it, in the scene.
    seen: BoxClip,
    /// The same on the canvas, along each axis.
    edges: [[f64; 2]; 2],
    /// The box of a glass that is not upright.
    turned: Option<BoxClip>,
    /// Whether the cells beside the box weigh as well; what they hold in a round clip is not known, so such a glass weighs its box alone.
    shows_beyond: bool,
}

/// The blurred backdrop in the cells of a lattice, for each pass that is drawn.
enum BlurredCells {
    /// Whether the cells have holes, of which their alpha tells.
    Redrawn([PictureAxis; 2], Vec<PictureCells>, bool),
    Canvas([CanvasAxis; 2], BlurredCanvas),
}

impl CpuTinySkiaBackend<'_> {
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
    ) -> DesignResult<Option<(PixelRegion, Pixmap, MemoryReservation)>> {
        let view = surfaces.view();
        let corner = view.frame.texel();
        let (width, height) = surfaces.size();
        let [left, top] = corner.map(f64::from);
        let own = blur.place.bounds_of(&blur.path);
        let on_canvas = own.map(|[x0, y0, x1, y1]| [x0 + left, y0 + top, x1 + left, y1 + top]);
        let Some(glass) = on_canvas.and_then(|glass| surfaces.within_clips(glass)) else {
            return Ok(None);
        };
        let [x0, y0, x1, y1] = glass;
        let in_surface = [x0 - left, y0 - top, x1 - left, y1 - top];
        let region = PixelRegion::around(in_surface, (0.0, 0.0), 0, width, height);
        let rows = self.surface_rows(view, height);
        let Some(region) = region.and_then(|region| region.within_rows(rows)) else {
            return Ok(None);
        };
        let on_root = |axis: usize, [low, high]: [i64; 2]| {
            corner[axis].saturating_add(low as i32)..corner[axis].saturating_add(high as i32)
        };
        let seen = [
            on_root(0, [region.min_x, region.max_x]),
            on_root(1, [region.min_y, region.max_y]),
        ];

        let radius = f64::from(blur.radius) * f64::from(self.eff_scale);
        let is_straight = blur.is_rect && !in_layer;
        let ground = Lattice::of_glass(radius, is_straight, false);
        let inside = Lattice::of_glass(radius, is_straight, blur.is_in_round_clip);
        let redrawn = if surfaces.is_in_blur() {
            None
        } else {
            self.redrawn(dl, view, blur, glass, below, [ground, inside])?
        };
        let cells = match redrawn {
            Some(redrawn) => self.blur_redrawn(&redrawn, view, [ground, inside], &seen)?,
            None => {
                let held = [
                    on_root(0, [0, width.into()]),
                    on_root(1, [0, height.into()]),
                ];
                let axes = [0, 1].map(|axis: usize| {
                    let edges = [glass[axis], glass[axis + 2]];
                    CanvasAxis::new(inside, axis, seen[axis].clone(), edges, held[axis].clone())
                });
                let whole = self.background_blur_region(blur, (width, height));
                match self.blur_canvas(dl, surfaces, scratch, inside, axes, whole)? {
                    Some(cells) => cells,
                    None => return Ok(None),
                }
            }
        };
        let (mut pixels, res) = self.alloc_pixmap_evicting(region.width(), region.height())?;
        self.show_cells(&cells, &mut pixels, &seen)?;
        Ok(Some((region, pixels, res)))
    }

    /// What Figma draws again; `None` over a page that is not known to be opaque, where the canvas is all there is.
    ///
    /// `glass` is the box of what is seen on the canvas. The lattices are for all but the content of a round clip and for that, which is wanted apart if they differ.
    fn redrawn(
        &self,
        dl: &DisplayList,
        view: ReplayView,
        blur: &ResolvedBgBlur,
        glass: [f64; 4],
        below: usize,
        [ground, inside]: [Lattice; 2],
    ) -> DesignResult<Option<Redrawn>> {
        let Some(underlay) = dl.underlay.as_deref() else {
            return Ok(None);
        };
        let (Some(page), CanvasPage::Opaque) =
            (underlay.background, CanvasPage::of(Some(underlay)))
        else {
            return Ok(None);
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
        let margin = 1.0 + (cell + 3.0) / f64::from(ts.m00).min(f64::from(ts.m11));
        let [x0, y0, x1, y1] = seen;
        let around = [x0 - margin, y0 - margin, x1 + margin, y1 + margin];
        let [_, _, width, height] = dl.crop_bounds;
        let size = [width, height].map(|side| (side * self.eff_scale).ceil().max(1.0) as u32);
        // Less than any px, so that what only touches the box is left out.
        let box_of = [x0 + SLIVER, y0 + SLIVER, x1 - SLIVER, y1 - SLIVER];
        // Beside each side of the box; only what lies there and in the box, too, is ever read of what is beyond.
        let beside = [0, 1, 2, 3].map(|side: usize| {
            let mut strip = around;
            strip[(side + 2) % 4] = seen[side];
            strip
        });
        let mut touchers = [underlay, dl].map(|list| {
            let boxes = [around, box_of, beside[0], beside[1], beside[2], beside[3]];
            boxes.map(|area| Toucher::new(list, ts, self.eff_scale, size, area))
        });
        let backdrop = dl.backdrop(
            below,
            around.map(|v| v as f32),
            page,
            ground != inside,
            &self.budget,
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
        let own_box = (PathData::rect(blur.path.bounds), blur.transform);
        Ok(Some(Redrawn {
            backdrop,
            seen: (
                PathData::rect(seen.map(|v| v as f32)),
                Transform2D::identity(),
            ),
            edges: [[glass[0], glass[2]], [glass[1], glass[3]]],
            turned: (!blur.is_upright).then_some(own_box),
            shows_beyond: ground.per_cell() == 1 && !blur.is_in_round_clip,
        }))
    }

    /// The blurred cells of what is drawn again. The lattices have the same cells, for the content of a round clip and for all else.
    fn blur_redrawn(
        &mut self,
        redrawn: &Redrawn,
        view: ReplayView,
        [ground, inside]: [Lattice; 2],
        seen: &[Range<i32>; 2],
    ) -> DesignResult<BlurredCells> {
        let axes_of = |lattice: Lattice| {
            [0, 1].map(|axis: usize| PictureAxis::new(lattice, axis, seen[axis].clone()))
        };
        let axes = axes_of(ground);
        // Texels that are reduced later are cut on their own.
        let edges = (axes[0].per_cell() == 1).then_some(redrawn.edges);
        let places = [0, 1].map(|axis: usize| axes[axis].places(redrawn.edges[axis]));
        let upright = edges.is_none().then_some(&redrawn.seen);
        let clips: Vec<&BoxClip> = upright.into_iter().chain(&redrawn.turned).collect();
        let mut blurred = Vec::with_capacity(self.passes.range().len());
        for pass in self.passes.range() {
            let kept = Kept { edges, below: None };
            let below = &redrawn.backdrop.below;
            let mut cells = self.backdrop_cells(&clips, below, &axes, (view, pass), kept)?;
            if let Some(list) = &redrawn.backdrop.inside {
                let kept = Kept {
                    edges,
                    below: Some(&cells),
                };
                cells = self.backdrop_cells(&clips, list, &axes_of(inside), (view, pass), kept)?;
            }
            if !redrawn.shows_beyond {
                blurred.push(cells.blurred(ground, true, self.rounding));
                continue;
            }
            let has_edge = places.iter().any(|axis| PictureAxis::has_edge(axis));
            let beyond = if has_edge && !redrawn.backdrop.beyond.commands.is_empty() {
                let kept = Kept::default();
                let list = &redrawn.backdrop.beyond;
                Some(self.backdrop_cells(&[], list, &axes, (view, pass), kept)?)
            } else {
                None
            };
            blurred.push(cells.boxed(ground, beyond.as_ref(), &places, pass, self.rounding));
        }
        Ok(BlurredCells::Redrawn(axes, blurred, !redrawn.shows_beyond))
    }

    /// The cells of one list, cut by the box of a glass: as a whole between edges, or texel by texel by `clips`.
    fn backdrop_cells(
        &mut self,
        clips: &[&BoxClip],
        list: &DisplayList,
        axes: &[PictureAxis; 2],
        at: (ReplayView, usize),
        kept: Kept<'_>,
    ) -> DesignResult<PictureCells> {
        // Such a layer blurs what lies around it, too.
        let reads_around = list.commands.iter().any(|cmd| match cmd {
            PaintCmd::PushPassThroughLayer {
                layer_blur_radius, ..
            } => layer_blur_radius.is_some_and(|radius| radius > 0.0),
            _ => false,
        });
        let extent = if reads_around {
            Extent::Whole
        } else {
            Extent::Read
        };
        // The keys of these are the indices of the commands and Booleans of one list.
        let strokes = std::mem::take(&mut self.stroke_cache);
        let stroke_bytes = std::mem::take(&mut self.stroke_cache_bytes);
        let boolean = self.boolean_cache.take();
        let cells = self.draw_pictures(axes, at, extent, kept, &mut |backend, picture, view| {
            backend.replay_under_boxes(list, clips, picture, view)
        });
        (self.stroke_cache, self.stroke_cache_bytes) = (strokes, stroke_bytes);
        self.boolean_cache = boolean;
        cells
    }

    /// The blurred canvas as it is; `None` if the glass sees nothing of it.
    ///
    /// `whole` is the box of the glass in the innermost surface.
    fn blur_canvas(
        &mut self,
        dl: &DisplayList,
        surfaces: &SurfaceStack<'_>,
        scratch: Option<Scratch<'_>>,
        lattice: Lattice,
        axes: [CanvasAxis; 2],
        whole: Option<PixelRegion>,
    ) -> DesignResult<Option<BlurredCells>> {
        if axes.iter().any(|axis| axis.read.is_empty()) {
            return Ok(None);
        }
        let view = surfaces.view();
        let corner = view.frame.texel();
        let (width, height) = surfaces.size();
        let along = |axis: usize| {
            [axes[axis].read.start, axes[axis].read.end]
                .map(|at| i64::from(at) - i64::from(corner[axis]))
        };
        let ([min_x, max_x], [min_y, max_y]) = (along(0), along(1));
        let mut region = PixelRegion {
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
        if page == CanvasPage::Unknown {
            // The holes in it are closed from around.
            let fill = clamp_effect_sigma(BACKDROP_FILL_RADIUS, self.eff_scale);
            let reach = i64::from(blur_reach(fill));
            let wider = PixelRegion {
                min_x: (min_x - reach).max(0),
                min_y: (min_y - reach).max(0),
                max_x: (max_x + reach).min(width.into()),
                max_y: (max_y + reach).min(height.into()),
            };
            let wider = whole.and_then(|whole| wider.intersect(whole));
            region = wider.map_or(region, |wider| wider.union(region));
        }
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
        if page == CanvasPage::Unknown {
            self.close_gaps(&mut pixels, underlay, view, &layers)?;
        }
        let _cells_res = self.try_reserve_evicting(BlurredCanvas::bytes(axes.each_ref()))?;
        let corner = view.frame.texel();
        let data = pixels.data().as_chunks::<4>().0;
        let samples = (self.passes.range(), self.rounding);
        let is_opaque = page == CanvasPage::Opaque;
        let blurred = BlurredCanvas::new(lattice, axes.each_ref(), is_opaque, samples, |x, y| {
            let [x, y] = [x - corner[0], y - corner[1]].map(|at| at as usize);
            data[y * size[0] as usize + x]
        });
        Ok(Some(BlurredCells::Canvas(axes, blurred)))
    }

    /// Stores what the texels `seen` of the canvas interpolate between the cells.
    fn show_cells(
        &self,
        cells: &BlurredCells,
        pixels: &mut Pixmap,
        [columns, lines]: &[Range<i32>; 2],
    ) -> DesignResult<()> {
        let noise = NoiseTile::get().map_err(|error| DesignError::Render(error.to_string()))?;
        let (passes, rounding) = (self.passes, self.rounding);
        let width = pixels.width() as usize;
        let out = pixels.data_mut().as_chunks_mut::<4>().0;
        for ((row, y), out) in (0..).zip(lines.clone()).zip(out.chunks_exact_mut(width)) {
            let line = match cells {
                BlurredCells::Redrawn(..) => None,
                BlurredCells::Canvas(axes, blurred) => Some(blurred.row(&axes[1].steps[row])),
            };
            for ((column, x), pixel) in (0..).zip(columns.clone()).zip(out) {
                let offset = noise.at(x.cast_unsigned(), y.cast_unsigned());
                *pixel = passes.mean(|pass| {
                    let color = match (cells, &line) {
                        (BlurredCells::Redrawn(axes, cells, has_holes), _) => {
                            let steps: [&CanvasStep; 2] =
                                [&axes[0].steps[column], &axes[1].steps[row]];
                            let cells = &cells[pass - passes.range().start];
                            let color = cells.evaluate(steps, pass, rounding);
                            if *has_holes { weighed(color) } else { color }
                        }
                        (BlurredCells::Canvas(axes, _), Some(line)) => {
                            line.evaluate(&axes[0].steps[column], pass, rounding)
                        }
                        (BlurredCells::Canvas(..), None) => [0.0; 4],
                    };
                    if color[3] <= 0.0 {
                        return [0; 4];
                    }
                    dithered(color, offset).map(store)
                });
            }
        }
        Ok(())
    }

    /// Lays a wider blur of `canvas`, itself laid over itself until it is opaque, below it; the GPU runs the same steps.
    fn close_gaps(
        &mut self,
        canvas: &mut Pixmap,
        underlay: Option<&DisplayList>,
        view: ReplayView,
        layers: &Layers<'_>,
    ) -> DesignResult<()> {
        if canvas.pixels().iter().all(|px| px.alpha() == 255) {
            return Ok(());
        }
        let size = [canvas.width(), canvas.height()];
        let width = size[0] as usize;
        let sigma = clamp_effect_sigma(BACKDROP_FILL_RADIUS, self.eff_scale);
        self.run_with_eviction_retry(|budget| paint::gaussian_blur_pixmap(canvas, sigma, budget))?;
        let ground = match underlay {
            Some(_) => Some(self.ground(underlay, view, size)?),
            None => None,
        };
        // Joined once more, because a copy of the canvas would take as much memory again.
        let mut own = vec![PremultipliedColorU8::TRANSPARENT; width];
        for (y, row) in rows(canvas, width) {
            match &ground {
                Some((ground, _)) => own.copy_from_slice(&ground.pixels()[y * width..][..width]),
                None => own.fill(PremultipliedColorU8::TRANSPARENT),
            }
            layers.lay_over(&mut own, y);
            for (px, &own) in row.iter_mut().zip(&own) {
                let mut fill = *px;
                for _ in 0..BACKDROP_FILL_DOUBLINGS {
                    fill = source_over_premul(fill, fill);
                }
                *px = source_over_premul(own, fill);
            }
        }
        Ok(())
    }

    /// A surface at `view` that shows the page behind the export and nothing else.
    fn ground(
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
fn weighed(color: [f32; 4]) -> [f32; 4] {
    let alpha = color[3];
    if alpha <= 0.0 || alpha >= 1.0 {
        return color;
    }
    color.map(|channel| channel.min(alpha) / alpha)
}

fn rows(
    canvas: &mut Pixmap,
    width: usize,
) -> impl Iterator<Item = (usize, &mut [PremultipliedColorU8])> {
    canvas.pixels_mut().chunks_exact_mut(width).enumerate()
}

/// The open surfaces where a canvas lies in them.
struct Layers<'s> {
    surfaces: Vec<(&'s [PremultipliedColorU8], Window)>,
}

impl<'s> Layers<'s> {
    /// `at` is the corner of the canvas on the root.
    fn new(seen: &[SeenSurface<'s>], at: [i64; 2], size: [u32; 2]) -> DesignResult<Self> {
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
    fn lay_over(&self, row: &mut [PremultipliedColorU8], y: usize) {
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
