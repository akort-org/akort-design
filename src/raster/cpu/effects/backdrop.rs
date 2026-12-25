//! What a background blur sees: the page behind the export, then every open surface from the root inwards, in the box that the open clips leave; and its blur.

use std::ops::Range;

use tiny_skia::{FillRule, PathBuilder, Pixmap, PremultipliedColorU8};

use super::{CanvasFrame, PixelRegion, ResolvedBgBlur, canvas_path_bounds};
use crate::error::{DesignError, DesignResult};
use crate::limits::MemoryReservation;
use crate::raster::cpu::compositing::{SeenSurface, SurfaceStack};
use crate::raster::cpu::{CpuTinySkiaBackend, ReplayView};
use crate::raster::display_list::{DisplayList, Placement};
use crate::raster::effects::{CanvasPage, clamp_effect_sigma, layer_blur_px};
use crate::raster::exact::lattice::{BlurredCanvas, CanvasAxis, Lattice};
use crate::raster::exact::noise::NoiseTile;
use crate::raster::exact::{PASS_COUNT, dithered, over, store};
use crate::raster::halo::{BACKDROP_FILL_DOUBLINGS, BACKDROP_FILL_RADIUS};
use crate::raster::paint;
use crate::raster::surface::source_over_premul;

/// Pixels that stand in for a part of the innermost surface, and where they lie in it.
pub(super) type Scratch<'p> = (&'p Pixmap, PixelRegion);

impl CpuTinySkiaBackend<'_> {
    /// The blurred canvas in `region` of the innermost surface, which the box of the glass touches.
    pub(super) fn blurred_canvas(
        &mut self,
        dl: &DisplayList,
        surfaces: &SurfaceStack<'_>,
        scratch: Option<Scratch<'_>>,
        blur: &ResolvedBgBlur,
        region: PixelRegion,
        in_layer: bool,
    ) -> DesignResult<(Pixmap, MemoryReservation)> {
        let (left, top) = region.origin();
        let view = surfaces.view().shifted(left, top);
        let (x, y) = view.roi_offset;
        let mut seen = surfaces.seen_surfaces();
        if let (Some(innermost), Some((pixels, part))) = (seen.last_mut(), scratch) {
            innermost.pixels = pixels;
            innermost.origin[0] += part.min_x;
            innermost.origin[1] += part.min_y;
        }
        let size = [region.width(), region.height()];
        let mut layers = Layers::new(&seen, [x as i64, y as i64], size)?;
        let underlay = dl.underlay.as_deref();
        let (mut pixels, res) = self.ground(underlay, view, size)?;
        for (y, row) in rows(&mut pixels, size[0] as usize) {
            layers.lay_over(row, y);
        }
        let page = CanvasPage::of(underlay);
        let turned = if blur.is_upright {
            None
        } else {
            let (mut mask, res) = self.alloc_mask_evicting(size[0], size[1])?;
            let own_box = PathBuilder::from_rect(blur.path.bounds());
            let transform = region.localize(blur.transform);
            paint::fill_mask(
                &mut mask,
                &own_box,
                FillRule::Winding,
                transform,
                Placement::Grid,
            );
            Some((mask, res))
        };
        if let Some((mask, _)) = &turned {
            let window = Window {
                first: 0,
                stride: size[0] as usize,
            };
            layers.clips.push((mask.data(), window));
        }
        match page {
            CanvasPage::Unknown => self.close_gaps(&mut pixels, underlay, view, &layers)?,
            // What a round clip hides is closer to nothing than to what lies beside it.
            CanvasPage::Opaque => {
                for (y, row) in rows(&mut pixels, size[0] as usize) {
                    layers.cut(y, row);
                }
            }
            CanvasPage::Translucent => {}
        }

        let Some(open) = layers.clip_box(size) else {
            return Ok((pixels, res));
        };
        let corner = CanvasFrame::new(view, dl.crop_bounds).texel();
        let transform = region.localize(blur.transform);
        let Some(glass) = canvas_path_bounds(&blur.path, transform) else {
            return Ok((pixels, res));
        };
        let radius = f64::from(blur.radius) * f64::from(self.eff_scale);
        let lattice = Lattice::of_glass(radius, blur.is_rect && !in_layer, blur.is_in_round_clip);
        let axes = [0, 1].map(|axis: usize| {
            let from = corner[axis];
            let shown = open[axis].start + from..open[axis].end + from;
            let glass = [glass[axis], glass[axis + 2]].map(|edge| edge + f64::from(from));
            CanvasAxis::new(lattice, axis, shown.clone(), glass, shown)
        });
        self.blur_in_place(
            &mut pixels,
            (lattice, page == CanvasPage::Opaque),
            &axes,
            corner,
        )?;
        Ok((pixels, res))
    }

    /// Blurs the picture of a layer at `view`, whose texels stand in for what Figma draws of it again.
    pub(in crate::raster::cpu) fn blur_layer(
        &mut self,
        dl: &DisplayList,
        layer: &mut Pixmap,
        view: ReplayView,
        radius: f32,
    ) -> DesignResult<()> {
        if layer_blur_px(radius, self.eff_scale) == 0 {
            return Ok(());
        }
        let corner = CanvasFrame::new(view, dl.crop_bounds).texel();
        let lattice = Lattice::new(f64::from(radius) * f64::from(self.eff_scale));
        let size = [layer.width(), layer.height()];
        let axes = [0, 1].map(|axis: usize| {
            let from = corner[axis];
            CanvasAxis::of_layer(lattice, axis, from..from + size[axis] as i32)
        });
        self.blur_in_place(layer, (lattice, false), &axes, corner)
    }

    /// Replaces the texels of `axes` by the average of the four blurred passes; `corner` is the canvas texel of the first pixel.
    fn blur_in_place(
        &mut self,
        pixels: &mut Pixmap,
        (lattice, is_opaque): (Lattice, bool),
        axes: &[CanvasAxis; 2],
        corner: [i32; 2],
    ) -> DesignResult<()> {
        let axes = axes.each_ref();
        let _cells_res = self.try_reserve_evicting(BlurredCanvas::bytes(axes))?;
        let noise = NoiseTile::get().map_err(|error| DesignError::Render(error.to_string()))?;
        let stride = pixels.width() as usize;
        let size = [pixels.width(), pixels.height()];
        let at = |x: i32, y: i32| (y - corner[1]) as usize * stride + (x - corner[0]) as usize;
        let data = pixels.data_mut().as_chunks_mut::<4>().0;
        let blurred = BlurredCanvas::new(lattice, axes, is_opaque, self.rounding, |x, y| {
            let is_inside = |at: i32, corner: i32, side: u32| {
                (0..i64::from(side)).contains(&(i64::from(at) - i64::from(corner)))
            };
            if is_inside(x, corner[0], size[0]) && is_inside(y, corner[1], size[1]) {
                data[at(x, y)]
            } else {
                [0; 4]
            }
        });
        let [across, down] = axes;
        for (y, step) in (down.seen.start..).zip(&down.steps) {
            let row = blurred.row(step);
            for (x, right) in (across.seen.start..).zip(&across.steps) {
                let offset = noise.at(x as u32, y as u32);
                let mut sums = [0_u32; 4];
                for pass in 0..PASS_COUNT {
                    let color = row.evaluate(right, pass, self.rounding);
                    if color[3] <= 0.0 {
                        continue;
                    }
                    let color = dithered(color, offset);
                    for (sum, channel) in sums.iter_mut().zip(color) {
                        *sum += u32::from(store(channel));
                    }
                }
                let [r, g, b, a] = sums.map(|sum| ((sum + 2) / 4) as u8);
                // tiny-skia refuses the rgb above alpha that dither gives.
                data[at(x, y)] = [r.min(a), g.min(a), b.min(a), a];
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

fn rows(
    canvas: &mut Pixmap,
    width: usize,
) -> impl Iterator<Item = (usize, &mut [PremultipliedColorU8])> {
    canvas.pixels_mut().chunks_exact_mut(width).enumerate()
}

/// The open surfaces and clips where a canvas lies in them.
struct Layers<'s> {
    surfaces: Vec<(&'s [PremultipliedColorU8], Window)>,
    clips: Vec<(&'s [u8], Window)>,
}

impl<'s> Layers<'s> {
    /// `at` is the corner of the canvas on the root.
    fn new(seen: &[SeenSurface<'s>], at: [i64; 2], size: [u32; 2]) -> DesignResult<Self> {
        let (mut surfaces, mut clips) = (Vec::new(), Vec::new());
        for surface in seen {
            if !surface.is_repeated {
                let pixels = surface.pixels;
                let outer = [pixels.width(), pixels.height()];
                let window = Window::new(outer, surface.origin, at, size)?;
                surfaces.push((pixels.pixels(), window));
            }
            if let Some((mask, origin)) = surface.clip {
                let window = Window::new([mask.width(), mask.height()], origin, at, size)?;
                clips.push((mask.data(), window));
            }
        }
        Ok(Self { surfaces, clips })
    }

    /// Joins the surfaces with row `y` of the canvas.
    fn lay_over(&self, row: &mut [PremultipliedColorU8], y: usize) {
        for (pixels, window) in &self.surfaces {
            for (px, above) in row.iter_mut().zip(window.row(pixels, y)) {
                *px = joined(*above, *px);
            }
        }
    }

    /// Leaves of the pixels of row `y` what the clips do.
    fn cut(&self, y: usize, row: &mut [PremultipliedColorU8]) {
        for (mask, window) in &self.clips {
            for (px, &cover) in row.iter_mut().zip(window.row(mask, y)) {
                *px = scale_premul(*px, cover);
            }
        }
    }

    /// The box of all pixels that no clip hides; `None` if there are none.
    ///
    /// Round corners of a clip cut nothing that a glass blurs.
    fn clip_box(&self, [width, height]: [u32; 2]) -> Option<[Range<i32>; 2]> {
        let (mut across, mut down) = (0..width as usize, 0..height as usize);
        for (mask, window) in &self.clips {
            let (mut left, mut right) = (usize::MAX, 0);
            let (mut top, mut bottom) = (usize::MAX, 0);
            for y in down.clone() {
                let row = &window.row(mask, y)[..width as usize];
                let Some(first) = row.iter().position(|cover| *cover > 0) else {
                    continue;
                };
                let last = row.iter().rposition(|cover| *cover > 0).unwrap_or(first);
                (left, right) = (left.min(first), right.max(last + 1));
                (top, bottom) = (top.min(y), y + 1);
            }
            across = across.start.max(left)..across.end.min(right);
            down = down.start.max(top)..down.end.min(bottom);
        }
        let is_seen = !across.is_empty() && !down.is_empty();
        is_seen.then(|| [across, down].map(|axis| axis.start as i32..axis.end as i32))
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
