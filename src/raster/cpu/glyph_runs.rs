//! Text whose glyphs overlap, blended once where they do.

use tiny_skia::{FillRule, Mask, PathBuilder, Pixmap, Point, Rect, Transform};

use crate::error::DesignResult;
use crate::ir::BlendMode;
use crate::raster::display_list::{DisplayList, GlyphRun, PaintCmd, Placement};
use crate::raster::masks::intersect_mask_in_place;

use super::CpuTinySkiaBackend;
use super::compositing::SurfaceStack;
use super::images::PaintGeometry;
use super::replay::{malformed, path_data};
use super::row_cull::fill_mask_rows;

/// Whole pixels `[left, top, right, bottom]` of the canvas.
type PixelBox = [u32; 4];

/// Whether a second glyph changes what the first one drew, which an opaque one in a Normal blend does not.
fn shows_overlaps(cmd: Option<&PaintCmd>) -> bool {
    match cmd {
        Some(PaintCmd::FillPath {
            paint,
            blend_mode,
            opacity,
            ..
        }) => {
            let Some(color) = paint.constant_color() else {
                return false;
            };
            let is_normal = matches!(blend_mode, BlendMode::Normal | BlendMode::PassThrough);
            let alpha = color.a.clamp(0.0, 1.0) * opacity.clamp(0.0, 1.0);
            alpha > 0.0 && (alpha < 1.0 || !is_normal)
        }
        _ => false,
    }
}

/// The pixels that a path with `bounds` can touch; `None` if it lies beside the canvas.
fn pixel_box([x0, y0, x1, y1]: [f32; 4], ts: Transform, size: (u32, u32)) -> Option<PixelBox> {
    let mut corners = [[x0, y0], [x1, y0], [x0, y1], [x1, y1]].map(|[x, y]| Point::from_xy(x, y));
    ts.map_points(&mut corners);
    let [mut left, mut top] = [f32::INFINITY; 2];
    let [mut right, mut bottom] = [f32::NEG_INFINITY; 2];
    for p in corners {
        (left, right) = (left.min(p.x), right.max(p.x));
        (top, bottom) = (top.min(p.y), bottom.max(p.y));
    }
    let (w, h) = (size.0 as f32, size.1 as f32);
    let found = [
        left.floor().clamp(0.0, w) as u32,
        top.floor().clamp(0.0, h) as u32,
        right.ceil().clamp(0.0, w) as u32,
        bottom.ceil().clamp(0.0, h) as u32,
    ];
    (found[0] < found[2] && found[1] < found[3]).then_some(found)
}

fn any_boxes_meet(glyphs: &[(usize, PixelBox)]) -> bool {
    let mut boxes: Vec<PixelBox> = glyphs.iter().map(|&(_, found)| found).collect();
    boxes.sort_unstable();
    boxes.iter().enumerate().any(|(at, a)| {
        let mut beside = boxes.iter().skip(at + 1).take_while(|b| b[0] < a[2]);
        beside.any(|b| a[1] < b[3] && b[1] < a[3])
    })
}

/// Adds the coverage in `glyph` to `sum`, marks in `shared` what both cover, and empties `glyph`.
fn add_glyph(glyph: &mut Mask, sum: &mut Mask, shared: &mut Mask, found: PixelBox) -> bool {
    let (w, h) = (glyph.width(), glyph.height());
    // One pixel more on each side, so that nothing stays behind for the next glyph.
    let [left, top] = [found[0], found[1]].map(|v| v.saturating_sub(1));
    let [right, bottom] = [(found[2] + 1).min(w), (found[3] + 1).min(h)];
    let mut any_shared = false;
    for y in top..bottom {
        let row = y as usize * w as usize;
        let range = row + left as usize..row + right as usize;
        let covers = glyph.data_mut()[range.clone()].iter_mut();
        let sums = sum.data_mut()[range.clone()].iter_mut();
        let marks = shared.data_mut()[range].iter_mut();
        for ((cover, sum), mark) in covers.zip(sums).zip(marks) {
            if *cover == 0 {
                continue;
            }
            if *sum > 0 {
                *mark = 255;
                any_shared = true;
            }
            let open = u16::from(255 - *sum) * u16::from(255 - *cover);
            *sum = 255 - ((open + 127) / 255) as u8;
            *cover = 0;
        }
    }
    any_shared
}

impl CpuTinySkiaBackend<'_> {
    /// Draws the run that starts at `idx` as one shape if its overlaps show, and returns the command after it.
    pub(super) fn replay_glyph_run(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        idx: usize,
    ) -> DesignResult<Option<usize>> {
        if !shows_overlaps(dl.commands.get(idx)) {
            return Ok(None);
        }
        let Some(run) = dl.glyph_run_at(idx).map(GlyphRun::commands) else {
            return Ok(None);
        };
        let (view, size) = (surfaces.view(), surfaces.size());
        let mut glyphs = Vec::new();
        for at in run.clone() {
            let Some(PaintCmd::FillPath {
                path, transform, ..
            }) = dl.commands.get(at)
            else {
                return Err(malformed(at, "a glyph run holds more than fills"));
            };
            let bounds = path_data(dl, *path)?.bounds;
            if self.index_after_hidden(dl, at, view)?.is_none()
                && let Some(found) = pixel_box(bounds, view.canvas_ts(*transform), size)
            {
                glyphs.push((at, found));
            }
        }
        let is_drawn = any_boxes_meet(&glyphs) && self.blend_once(dl, surfaces, &glyphs)?;
        Ok(is_drawn.then_some(run.end))
    }

    /// Returns `false`, with nothing drawn, if no pixel belongs to two glyphs.
    fn blend_once(
        &mut self,
        dl: &DisplayList,
        surfaces: &mut SurfaceStack<'_>,
        glyphs: &[(usize, PixelBox)],
    ) -> DesignResult<bool> {
        let (view, (w, h)) = (surfaces.view(), surfaces.size());
        let rows = self.surface_rows(view, h);
        let (mut sum, _sum_res) = self.alloc_mask_evicting(w, h)?;
        let (mut shared, _shared_res) = self.alloc_mask_evicting(w, h)?;
        let (mut glyph, glyph_res) = self.alloc_mask_evicting(w, h)?;
        let mut any_shared = false;
        for &(at, found) in glyphs {
            let Some(PaintCmd::FillPath {
                path,
                fill_rule,
                transform,
                ..
            }) = dl.commands.get(at)
            else {
                return Err(malformed(at, "a glyph run holds more than fills"));
            };
            let data = path_data(dl, *path)?;
            if let Some(path) = data.to_tiny_skia_path() {
                let ts = view.canvas_ts(*transform);
                fill_mask_rows(
                    &mut glyph,
                    &path,
                    fill_rule.to_skia(),
                    ts,
                    data.placement,
                    rows,
                );
                any_shared |= add_glyph(&mut glyph, &mut sum, &mut shared, found);
            }
        }
        if !any_shared {
            return Ok(false);
        }
        drop((glyph, glyph_res));

        let mut apart = shared;
        for (sum, mark) in sum.data_mut().iter_mut().zip(apart.data_mut()) {
            // A mark is 255 or 0.
            *sum &= *mark;
            *mark = !*mark;
        }
        let (target, clip) = surfaces.target_and_clip();
        if let Some(clip) = clip {
            intersect_mask_in_place(&mut sum, clip);
            intersect_mask_in_place(&mut apart, clip);
        }
        // Pixels of a single glyph keep the rounding they have without a run.
        for &(at, _) in glyphs {
            self.replay_fill(dl, target, Some(&apart), view, at)?;
        }
        self.fill_mask(dl, target, &sum, glyphs)?;
        Ok(true)
    }

    /// Paints what `mask` covers once with the paint of the glyphs.
    fn fill_mask(
        &mut self,
        dl: &DisplayList,
        target: &mut Pixmap,
        mask: &Mask,
        glyphs: &[(usize, PixelBox)],
    ) -> DesignResult<()> {
        let all = glyphs.iter().copied().reduce(|(at, a), (_, b)| {
            let [left, top] = [a[0].min(b[0]), a[1].min(b[1])];
            (at, [left, top, a[2].max(b[2]), a[3].max(b[3])])
        });
        let Some((at, [left, top, right, bottom])) = all else {
            return Ok(());
        };
        let Some(PaintCmd::FillPath {
            node_size,
            paint,
            blend_mode,
            opacity,
            ..
        }) = dl.commands.get(at)
        else {
            return Err(malformed(at, "a glyph run holds more than fills"));
        };
        let area = Rect::from_ltrb(left as f32, top as f32, right as f32, bottom as f32)
            .ok_or_else(|| malformed(at, "a glyph run covers no area"))?;
        let geom = PaintGeometry {
            path: &PathBuilder::from_rect(area),
            fill_rule: FillRule::Winding,
            transform: Transform::identity(),
            placement: Placement::Grid,
            node_size: *node_size,
            rows: None,
            // Runs are solid, see `shows_overlaps`.
            origin: [0; 2],
        };
        self.dispatch_paint_fill(dl, target, Some(mask), geom, paint, *blend_mode, *opacity)
    }
}

#[cfg(test)]
#[path = "glyph_runs_tests.rs"]
mod tests;
