//! S8 and S13 without a card: the samples of a shape, counted over the lines and exact curves of its outline.

use std::ops::Range;

use tiny_skia::Mask;

use crate::error::DesignResult;
use crate::raster::display_list::PathFillRule;
use crate::raster::exact::PASS_COUNT;
use crate::raster::exact::curve::{CurveArea, TexelWindow, UNITS_PER_TEXEL, line_crossing};
use crate::raster::masks::MaskBounds;
use crate::raster::outline::{CanvasTransform, Outline, Step};

/// Transforms whose largest stretch is at or below this collapse every path to nothing.
pub(in crate::raster) const MIN_STRETCH: f64 = 1e-12;

/// Coverage of a texel by how many of its samples lie in the shape.
const COVERAGE: [u8; PASS_COUNT + 1] = [0, 64, 128, 191, 255];

/// The samples that one replay stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Passes {
    /// One sample per texel: every coverage is 0 or 255.
    One(usize),
    /// The mean of all four, for a canvas that is drawn only once.
    Mean,
}

impl Passes {
    pub(crate) fn range(self) -> Range<usize> {
        match self {
            Self::One(pass) => pass..pass + 1,
            Self::Mean => 0..PASS_COUNT,
        }
    }

    fn coverage(self, samples: usize) -> u8 {
        match self {
            Self::One(_) => 255 * samples.min(1) as u8,
            Self::Mean => COVERAGE[samples],
        }
    }

    /// What the passes leave together of a pixel that `of_pass` gives for each.
    pub(crate) fn mean(self, mut of_pass: impl FnMut(usize) -> [u8; 4]) -> [u8; 4] {
        if let Self::One(pass) = self {
            return of_pass(pass);
        }
        let mut sums = [PASS_COUNT / 2; 4];
        for pass in self.range() {
            for (sum, channel) in sums.iter_mut().zip(of_pass(pass)) {
                *sum += usize::from(channel);
            }
        }
        sums.map(|sum| (sum / PASS_COUNT) as u8)
    }
}

/// An outline where it lies on the canvas, seen from a surface.
#[derive(Clone, Copy)]
pub(crate) struct Shape<'p> {
    pub(crate) outline: Outline<'p>,
    pub(crate) fill_rule: PathFillRule,
    pub(crate) place: CanvasTransform,
}

/// Where the outline crosses a line of samples: every texel from `column` on lies right of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Crossing {
    row: u32,
    column: u32,
    pass: u8,
    winding: i8,
}

struct Crossings {
    found: Vec<Crossing>,
    width: u32,
    rows: Range<i32>,
    passes: Passes,
}

impl Crossings {
    fn push(&mut self, row: u32, column: i64, pass: usize, winding: i32) {
        if column < i64::from(self.width) {
            self.found.push(Crossing {
                row,
                column: column.max(0) as u32,
                pass: pass as u8,
                winding: winding as i8,
            });
        }
    }

    fn line(&mut self, from: [f32; 2], to: [f32; 2]) {
        // Vertices lie on this grid already, except where f32 has no room for it.
        let ends = [from, to].map(|point| {
            point.map(|v| (f64::from(v) * f64::from(UNITS_PER_TEXEL)).round_ties_even() as i32)
        });
        let [top, bottom] = [ends[0][1].min(ends[1][1]), ends[0][1].max(ends[1][1])]
            .map(|units| units.div_euclid(UNITS_PER_TEXEL));
        for row in top.max(self.rows.start)..bottom.saturating_add(1).min(self.rows.end) {
            for pass in self.passes.range() {
                if let Some((column, winding)) = line_crossing(ends, row, pass) {
                    self.push(row as u32, column, pass, winding);
                }
            }
        }
    }
}

impl Shape<'_> {
    /// Calls `emit` with the row, the columns and the coverage of every run of covered texels, from the top left to the bottom right.
    pub(crate) fn spans(
        &self,
        passes: Passes,
        [width, height]: [u32; 2],
        rows: Option<(u32, u32)>,
        mut emit: impl FnMut(u32, Range<u32>, u8),
    ) -> DesignResult<()> {
        let (top, bottom) = rows.unwrap_or((0, height));
        let rows = top as i32..bottom.min(height) as i32;
        if rows.is_empty() || width == 0 || self.place.max_stretch() <= MIN_STRETCH {
            return Ok(());
        }
        let mut crossings = Crossings {
            found: Vec::new(),
            width,
            rows: rows.clone(),
            passes,
        };
        let [left, first] = self.place.origin();
        let window = TexelWindow::new(
            left..left.saturating_add_unsigned(width),
            first.saturating_add(rows.start)..first.saturating_add(rows.end),
        )?;
        let mut curve_rows = Vec::new();
        let (mut start, mut last) = ([0.0; 2], [0.0; 2]);
        self.outline.walk(&self.place, &mut |step| {
            let to = match step {
                Step::Start(to) => {
                    crossings.line(last, start);
                    start = to;
                    last = to;
                    return Ok(());
                }
                Step::Line(to) => to,
                Step::Curve(curve) => {
                    CurveArea::new(&curve)?.append_rows(&window, &mut curve_rows);
                    self.place.in_frame_texels(curve.end())
                }
                Step::Close => start,
            };
            crossings.line(last, to);
            last = to;
            Ok(())
        })?;
        crossings.line(last, start);
        for found in curve_rows {
            let row = rows.start as u32 + u32::from(found.row);
            for pass in passes.range() {
                let [from, to] = [found.start[pass], found.end[pass]].map(i64::from);
                if from < to {
                    crossings.push(row, from, pass, found.winding.into());
                    crossings.push(row, to, pass, -i32::from(found.winding));
                }
            }
        }
        self.sweep(crossings, &mut emit);
        Ok(())
    }

    fn sweep(&self, crossings: Crossings, emit: &mut impl FnMut(u32, Range<u32>, u8)) {
        let Crossings {
            mut found,
            width,
            passes,
            ..
        } = crossings;
        found.sort_unstable();
        for line in found.chunk_by(|a, b| a.row == b.row) {
            let mut windings = [0_i32; PASS_COUNT];
            for (at, crossing) in line.iter().enumerate() {
                windings[usize::from(crossing.pass)] += i32::from(crossing.winding);
                let end = line.get(at + 1).map_or(width, |next| next.column);
                if end == crossing.column {
                    continue;
                }
                let is_inside = |winding: &&i32| match self.fill_rule {
                    PathFillRule::NonZero => **winding != 0,
                    PathFillRule::EvenOdd => **winding % 2 != 0,
                };
                let samples = windings.iter().filter(is_inside).count();
                if samples > 0 {
                    emit(crossing.row, crossing.column..end, passes.coverage(samples));
                }
            }
        }
    }

    /// Writes the coverage into an empty mask and returns its box; rows outside `rows` stay as they are.
    pub(crate) fn fill_mask(
        &self,
        mask: &mut Mask,
        passes: Passes,
        rows: Option<(u32, u32)>,
    ) -> DesignResult<Option<MaskBounds>> {
        let size = [mask.width(), mask.height()];
        let data = mask.data_mut();
        let mut bounds: Option<MaskBounds> = None;
        self.spans(passes, size, rows, |row, columns, coverage| {
            let first = row as usize * size[0] as usize;
            data[first + columns.start as usize..first + columns.end as usize].fill(coverage);
            let (y, x0, x1) = (row as i32, columns.start as i32, columns.end as i32);
            let (left, top, right, _) = bounds.unwrap_or((x0, y, x1, y));
            bounds = Some((left.min(x0), top, right.max(x1), y + 1));
        })?;
        Ok(bounds)
    }

    /// The same shape in a surface whose corner lies at `corner` of this one.
    pub(crate) fn cropped_at(self, corner: [i32; 2]) -> Self {
        Self {
            place: self.place.cropped_at(corner),
            ..self
        }
    }
}

#[cfg(test)]
#[path = "coverage_tests.rs"]
mod tests;
