//! What the rows of a progressive blur have in common: the cells that count, and where the taps of a slanted axis look.

use std::ops::Range;

use super::super::PASS_COUNT;
use super::super::lattice::PictureAxis;
use super::rows::taps_of;
use super::{MAX_TAPS, ProgressiveAxis, ProgressiveTable};
use crate::raster::exact::lattice::SHARE_ONE;

/// Threads that one blur starts at most.
pub const MAX_BLUR_WORKERS: usize = 16;
/// Tap look-ups that are worth a thread of their own.
const TAPS_PER_WORKER: usize = 1 << 16;
/// Cells beyond its own on each side that a row buffer holds: the farthest tap, its bilinear neighbour and the rounding.
pub(super) const ROW_PAD: usize = MAX_TAPS + 4;
/// An f32 rounds the same way between two powers of two, so a tap keeps its shift for as long.
const SPANS_PER_TAP: usize = 32;

/// Glass box limits per column and row cell, from [`ProgressiveTable::box_limits`].
pub type BoxLimits = [Vec<[[i32; 2]; PASS_COUNT]>; 2];

/// Cells of the table that see the same tile and the same box.
#[derive(Debug, Clone)]
pub(super) struct Run {
    pub(super) cells: Range<usize>,
    /// Those that the canvas reads after each of the two stages.
    pub(super) kept: [Range<usize>; 2],
}

/// Neighbouring cells whose tap looks equally far away: at `shift` cells and `share` parts out of 256.
#[derive(Debug, Clone, Copy)]
pub(super) struct Span {
    pub(super) start: u16,
    pub(super) shift: i16,
    pub(super) share: u16,
}

/// Every tap of a slanted stage along the columns of a run.
#[derive(Debug, Clone, Default)]
struct Looks {
    /// Where the spans of a tap begin, for `2 * (distance - 1) + side`.
    starts: Vec<u32>,
    spans: Vec<Span>,
}

/// Cells to blur and looks to take, for all rows and passes of one table.
#[derive(Debug, Clone)]
pub struct BlurPlan {
    pub(super) columns: Vec<Run>,
    pub(super) rows: Vec<Run>,
    /// Per stage and run of columns; empty for an upright stage.
    looks: [Vec<Looks>; 2],
    pub(super) workers: usize,
}

/// The place of a coordinate between two cells, to the nearest 256th.
#[inline]
pub(super) fn quantize_shift(coord: f32) -> (i32, u32) {
    let i = coord.floor() as i32;
    let frac = coord - i as f32;
    let q = (frac * 256.0 + 0.5).floor() as u32;
    if q >= SHARE_ONE { (i + 1, 0) } else { (i, q) }
}

/// The coordinate `distance` cells along a direction before (`side` 0) or after (`side` 1) a cell.
#[inline]
pub(super) fn tap_coord(cell: usize, distance: usize, side: usize, direction: f32) -> f32 {
    let step = distance as f32 * direction;
    if side == 0 {
        cell as f32 - step
    } else {
        cell as f32 + step
    }
}

impl Looks {
    fn new(cells: usize, max_taps: usize, direction: f32) -> Self {
        let mut found = Self {
            starts: Vec::with_capacity(2 * max_taps + 1),
            spans: Vec::with_capacity(2 * max_taps * SPANS_PER_TAP),
        };
        for distance in 1..=max_taps {
            for side in 0..2 {
                found.starts.push(found.spans.len() as u32);
                let mut last = None;
                for cell in 0..cells {
                    let (at, share) = quantize_shift(tap_coord(cell, distance, side, direction));
                    let look = (at - cell as i32, share);
                    if last != Some(look) {
                        found.spans.push(Span {
                            start: cell as u16,
                            shift: look.0 as i16,
                            share: look.1 as u16,
                        });
                        last = Some(look);
                    }
                }
            }
        }
        found.starts.push(found.spans.len() as u32);
        found
    }

    fn bytes(max_taps: usize) -> usize {
        (2 * max_taps + 1) * size_of::<u32>() + 2 * max_taps * SPANS_PER_TAP * size_of::<Span>()
    }
}

/// Runs of cells with the same bounds and limits.
fn runs_of(bounds: &[[i32; 2]], limits: Option<&[[[i32; 2]; PASS_COUNT]]>) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    for cell in 0..bounds.len() {
        let is_same = cell > 0
            && bounds[cell] == bounds[cell - 1]
            && limits.is_none_or(|limits| limits[cell] == limits[cell - 1]);
        match runs.last_mut() {
            Some(run) if is_same => run.end = cell + 1,
            _ => runs.push(cell..cell + 1),
        }
    }
    for run in &runs {
        let own = [run.start as i32, run.end as i32];
        assert_eq!(bounds[run.start], own, "a run is all cells of its tile");
    }
    runs
}

impl BlurPlan {
    /// `shown` leaves out the cells that no canvas texel of these axes reads; without it all of them are blurred.
    pub fn new(
        axis: &ProgressiveAxis,
        table: &ProgressiveTable,
        limits: Option<&BoxLimits>,
        shown: Option<&[PictureAxis; 2]>,
    ) -> Self {
        let max_taps = most_taps(axis, table);
        let runs = [&table.col_bounds, &table.row_bounds];
        let [columns, rows] = [0, 1].map(|dim: usize| {
            let limits = limits.map(|limits| limits[dim].as_slice());
            let reach = axis.v_par[dim].abs() * max_taps as f32;
            let reach = if reach == 0.0 {
                0
            } else {
                reach.ceil() as usize + 2
            };
            let runs = runs_of(runs[dim], limits).into_iter();
            runs.map(|cells| {
                let last = shown.map_or(cells.clone(), |axes| shown_cells(&axes[dim], &cells));
                let first = read_cells(&last, &cells, reach, limits);
                Run {
                    cells,
                    kept: [first, last],
                }
            })
            .collect::<Vec<_>>()
        });
        let looks = [0, 1].map(|stage| {
            let [vx, vy] = axis.pass_direction(stage);
            if vx == 0.0 || vy == 0.0 {
                return Vec::new();
            }
            let looks = columns
                .iter()
                .map(|run| Looks::new(run.cells.len(), max_taps, vx));
            looks.collect()
        });
        let workers = workers_for(table.size, max_taps);
        Self {
            columns,
            rows,
            looks,
            workers,
        }
    }

    /// Upper bound of the heap bytes of a plan and of the row buffers of all its threads, or `None` on overflow; it does not hang on the cores of the machine.
    pub fn estimate_bytes(axis: &ProgressiveAxis, axes: &[PictureAxis; 2]) -> Option<usize> {
        let [columns, rows] = axes.each_ref().map(|axis| axis.parts.len());
        let runs = columns
            .checked_add(rows)?
            .checked_mul(size_of::<Run>() + size_of::<Looks>() * 2)?;
        let taps = (axis.max_taps as usize + 1).min(MAX_TAPS);
        let looks = if axis.v_par.contains(&0.0) {
            0
        } else {
            columns.checked_mul(2 * Looks::bytes(taps))?
        };
        let size = axes.each_ref().map(|axis| axis.cells as usize);
        let lines = super::passes::RowBuffers::bytes(size[0])?
            .checked_mul(workers_for(size, taps).min(size[1].max(1)))?;
        runs.checked_add(looks)?.checked_add(lines)
    }

    /// The same plan on so many threads, for tests of their count.
    #[cfg(test)]
    pub(super) fn on_workers(mut self, workers: usize) -> Self {
        self.workers = workers;
        self
    }

    /// Spans of the taps at `distance` to one `side`, for a run of columns.
    pub(super) fn spans(&self, stage: usize, run: usize, distance: usize, side: usize) -> &[Span] {
        let looks = &self.looks[stage][run];
        let at = 2 * (distance - 1) + side;
        &looks.spans[looks.starts[at] as usize..looks.starts[at + 1] as usize]
    }

    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        let runs = (self.columns.capacity() + self.rows.capacity()) * size_of::<Run>();
        let looks = self.looks.iter().map(|looks| {
            let lists = looks.iter().map(|looks| {
                looks.starts.capacity() * size_of::<u32>()
                    + looks.spans.capacity() * size_of::<Span>()
            });
            looks.capacity() * size_of::<Looks>() + lists.sum::<usize>()
        });
        runs + looks.sum::<usize>()
    }
}

/// Threads worth starting for a table; the same on every machine, which may have fewer cores.
fn workers_for([width, height]: [usize; 2], max_taps: usize) -> usize {
    let taps = width.saturating_mul(height).saturating_mul(max_taps + 1);
    (taps / TAPS_PER_WORKER).clamp(1, MAX_BLUR_WORKERS)
}

/// The taps of the largest radius of the table.
fn most_taps(axis: &ProgressiveAxis, table: &ProgressiveTable) -> usize {
    let mut most = 0;
    for pass in 0..PASS_COUNT {
        let ends = |line: &[[f32; PASS_COUNT]]| {
            let at = |pick: fn(f32, f32) -> f32| line.iter().map(|u| u[pass]).reduce(pick);
            [at(f32::min), at(f32::max)].map(|end| end.unwrap_or(0.0))
        };
        let (columns, rows) = (ends(&table.col_u), ends(&table.row_u));
        for end in 0..2 {
            most = most.max(taps_of(axis.radius_of(columns[end] + rows[end])));
        }
    }
    usize::from(most)
}

/// Cells of a run that the steps of the canvas and the sub-steps of a sharp tile read.
fn shown_cells(axis: &PictureAxis, cells: &Range<usize>) -> Range<usize> {
    let part = axis
        .parts
        .iter()
        .find(|part| part.table().start as usize == cells.start);
    part.map_or(cells.clone(), |part| {
        let shown = part.shown();
        let start = (shown.start.max(1) - 1) as usize;
        start.max(cells.start)..(shown.end as usize + 1).min(cells.end)
    })
}

/// Cells of a run that a stage reads for `kept` with taps up to `reach` cells away.
fn read_cells(
    kept: &Range<usize>,
    cells: &Range<usize>,
    reach: usize,
    limits: Option<&[[[i32; 2]; PASS_COUNT]]>,
) -> Range<usize> {
    let mut read = kept.clone();
    // Beside a glass box the middle of the kernel lies at its edge.
    for [low, high] in limits.into_iter().flat_map(|limits| limits[cells.start]) {
        let edge = |cell: usize| ((cell as i32 * 256).min(high).max(low) >> 8).max(0) as usize;
        read.start = read.start.min(edge(kept.start));
        read.end = read.end.max(edge(kept.end - 1) + 2);
    }
    read.start.saturating_sub(reach).max(cells.start)..(read.end + reach).min(cells.end)
}
