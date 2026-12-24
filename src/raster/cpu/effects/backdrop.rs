//! What a background blur sees: the page behind the export, then every open surface from the root inwards, all under the open clips.

use tiny_skia::{Pixmap, PremultipliedColorU8};

use super::{PixelRegion, ResolvedBgBlur};
use crate::error::{DesignError, DesignResult};
use crate::limits::MemoryReservation;
use crate::raster::cpu::compositing::{SeenSurface, SurfaceStack};
use crate::raster::cpu::{CpuTinySkiaBackend, ReplayView};
use crate::raster::display_list::DisplayList;
use crate::raster::effects::{CanvasPage, clamp_effect_sigma};
use crate::raster::exact::over;
use crate::raster::halo::{BACKDROP_FILL_DOUBLINGS, BACKDROP_FILL_RADIUS};
use crate::raster::paint::{self, Coverage};
use crate::raster::surface::source_over_premul;

/// Pixels that stand in for a part of the innermost surface, and where they lie in it.
pub(super) type Scratch<'p> = (&'p Pixmap, PixelRegion);

/// What a background blur reads, without what is cut off.
struct Canvas {
    pixels: Pixmap,
    page: CanvasPage,
    /// What the cuts leave; `None` where the page is opaque, so that the alpha says the same, or where nothing is cut.
    coverage: Option<Vec<u8>>,
    /// Held as long as the pixels.
    res: MemoryReservation,
    _coverage_res: MemoryReservation,
}

impl CpuTinySkiaBackend<'_> {
    /// The blurred canvas in `region` of the innermost surface.
    pub(super) fn blurred_canvas(
        &mut self,
        dl: &DisplayList,
        surfaces: &SurfaceStack<'_>,
        scratch: Option<Scratch<'_>>,
        blur: &ResolvedBgBlur,
        region: PixelRegion,
    ) -> DesignResult<(Pixmap, MemoryReservation)> {
        let mut canvas = self.canvas_behind(dl, surfaces, scratch, region, blur)?;
        let sigma = clamp_effect_sigma(blur.radius, self.eff_scale);
        let coverage = match (canvas.page, canvas.coverage.as_deref()) {
            (CanvasPage::Opaque, _) => Coverage::Alpha,
            (_, Some(plane)) => Coverage::Plane(plane),
            (_, None) => Coverage::Full,
        };
        self.run_with_eviction_retry(|budget| {
            paint::blur_covered_pixmap(&mut canvas.pixels, coverage, sigma, budget)
        })?;
        Ok((canvas.pixels, canvas.res))
    }

    /// The canvas as far as the outline of the glass and the open clips leave it.
    fn canvas_behind(
        &mut self,
        dl: &DisplayList,
        surfaces: &SurfaceStack<'_>,
        scratch: Option<Scratch<'_>>,
        region: PixelRegion,
        blur: &ResolvedBgBlur,
    ) -> DesignResult<Canvas> {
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
        let width = size[0] as usize;
        let underlay = dl.underlay.as_deref();
        let page = CanvasPage::of(underlay);

        let (mut pixels, res) = self.ground(underlay, view, size)?;
        for (y, row) in rows(&mut pixels, width) {
            layers.lay_over(row, y);
        }
        if page == CanvasPage::Unknown {
            self.close_gaps(&mut pixels, underlay, view, &layers)?;
        }
        let (mut outline, _outline_res) =
            self.alloc_mask_evicting(region.width(), region.height())?;
        let local_ts = region.localize(blur.transform);
        outline.fill_path(&blur.path, blur.fill_rule, true, local_ts);
        let own = Window {
            first: 0,
            stride: width,
        };
        layers.clips.push((outline.data(), own));
        let mut is_cut = false;
        for (y, row) in rows(&mut pixels, width) {
            let cut = |x: usize, cover| {
                is_cut |= cover < 255;
                row[x] = scale_premul(row[x], cover);
            };
            layers.cut(y, cut, width);
        }
        let mut coverage_res = self.try_reserve_evicting(0)?;
        let coverage = if page == CanvasPage::Opaque || !is_cut {
            None
        } else {
            let len = width * size[1] as usize;
            coverage_res = self.try_reserve_evicting(len)?;
            let mut coverage = vec![255_u8; len];
            for (y, row) in coverage.chunks_exact_mut(width).enumerate() {
                let scaled = |v: u8, cover: u8| (u16::from(v) * u16::from(cover) + 127) / 255;
                layers.cut(y, |x, cover| row[x] = scaled(row[x], cover) as u8, width);
            }
            Some(coverage)
        };
        Ok(Canvas {
            pixels,
            page,
            coverage,
            res,
            _coverage_res: coverage_res,
        })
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

    /// Calls `scale` with what each clip leaves of the pixels of row `y`.
    fn cut(&self, y: usize, mut scale: impl FnMut(usize, u8), width: usize) {
        for (mask, window) in &self.clips {
            for (x, &cover) in window.row(mask, y)[..width].iter().enumerate() {
                scale(x, cover);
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
