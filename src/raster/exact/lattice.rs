//! Shadows of large layers that Figma blurs as pictures: a coarse lattice per tile of the canvas, in integers up to the last interpolation.

use std::ops::Range;

use super::curve::{GridPoint, UNITS_PER_TEXEL};
use super::store::store_level;

/// How far above its place the silhouette is drawn, in canvas texels.
///
/// PROVISIONAL: measured at @2x only, where a quarter of an output pixel is as long; a calibration export at both scales has to decide.
const SILHOUETTE_RISE_TEXELS: f64 = 0.5;
const RISE_UNITS: i64 = (SILHOUETTE_RISE_TEXELS * UNITS_PER_TEXEL as f64) as i64;

const TILE_TEXELS: i64 = 512;
/// Lattice cells along the radius of the tent, unless the tile would need too many.
const CELLS_PER_RADIUS: i64 = 32;
const MAX_CELLS: i64 = 256;
/// Two shares and a byte fill 32 bits, so that every card interpolates without rounding.
pub const SHARE_ONE: u32 = 1 << 12;
/// The weights of a kernel sum to exactly this.
const WEIGHT_ONE: u32 = 1 << 24;

/// A closed silhouette on the canvas as lines between grid points.
#[derive(Debug, Clone, Default)]
pub struct Silhouette {
    lines: Vec<[GridPoint; 2]>,
    even_odd: bool,
}

impl Silhouette {
    pub fn new(lines: Vec<[GridPoint; 2]>, even_odd: bool) -> Self {
        Self { lines, even_odd }
    }

    /// Columns whose centres lie inside in the row of centres `row`, by the top-left rule.
    fn spans(&self, row: i64) -> Vec<Range<i64>> {
        let units = i64::from(UNITS_PER_TEXEL);
        let y = row * units + units / 2 + RISE_UNITS;
        let mut crossings: Vec<(i64, i32)> = Vec::new();
        for line in &self.lines {
            let [from, to] = line.map(|point| point.map(i64::from));
            let ([low, high], winding) = if from[1] < to[1] {
                ([from, to], 1)
            } else {
                ([to, from], -1)
            };
            if low[1] <= y && y < high[1] {
                let height = high[1] - low[1];
                let across = (low[0] - units / 2) * height + (y - low[1]) * (high[0] - low[0]);
                crossings.push((ceil_div(across, units * height), winding));
            }
        }
        crossings.sort_unstable();
        let mut spans: Vec<Range<i64>> = Vec::new();
        let (mut winding, mut start) = (0, 0);
        for (column, step) in crossings {
            let was_inside = self.is_inside(winding);
            winding += step;
            match (was_inside, self.is_inside(winding)) {
                (false, true) => start = column,
                (true, false) if start < column => spans.push(start..column),
                _ => {}
            }
        }
        spans
    }

    fn is_inside(&self, winding: i32) -> bool {
        if self.even_odd {
            winding % 2 != 0
        } else {
            winding != 0
        }
    }
}

fn ceil_div(value: i64, by: i64) -> i64 {
    -(-value).div_euclid(by)
}

/// Two neighbours and the share of the second one, out of [`SHARE_ONE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatticeStep {
    pub low: u32,
    pub high: u32,
    pub share: u32,
}

/// The lattice of one tile along one axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Axis {
    /// First canvas texel of the region that the tile is blurred from.
    origin: i64,
    /// Texels of that region.
    length: i64,
    cells: i64,
    radius: i64,
}

impl Axis {
    /// `end` cuts the last tile, as Figma does with layers this large.
    fn new(tile: i64, radius: i64, end: Option<i64>) -> Self {
        let start = tile * TILE_TEXELS;
        let stop = end.map_or(start + TILE_TEXELS, |end| end.min(start + TILE_TEXELS));
        let length = stop - start + 2 * radius;
        Self {
            origin: start - radius,
            length,
            cells: ceil_div(CELLS_PER_RADIUS * length, radius).min(MAX_CELLS),
            radius,
        }
    }

    /// The four silhouette texels that the two taps of a cell read, with weights out of `8 * cells`.
    fn taps(self, cell: i64) -> [(i64, u32); 4] {
        let one = 4 * self.cells;
        let centre = self.origin * one + (4 * cell + 2) * (self.length - 1);
        let tap = |at: i64| {
            let (texel, rest) = (at.div_euclid(one), at.rem_euclid(one));
            [(texel, (one - rest) as u32), (texel + 1, rest as u32)]
        };
        let ([a, b], [c, d]) = (tap(centre - self.length), tap(centre + self.length));
        [a, b, c, d]
    }

    /// The tent integrated over each cell, from the farthest cell on one side to the other.
    fn weights(self) -> Vec<u32> {
        let radius = (self.radius * self.cells) as f64 / self.length as f64;
        let reach = (radius + 0.5).ceil() as i64;
        let below = |t: f64| {
            let t = (t / radius).clamp(-1.0, 1.0);
            let part = if t < 0.0 {
                0.5 * ((1.0 + t) * (1.0 + t))
            } else {
                1.0 - 0.5 * ((1.0 - t) * (1.0 - t))
            };
            (part * f64::from(WEIGHT_ONE)).round() as u32
        };
        (-reach..=reach)
            .map(|cell| below(cell as f64 + 0.5) - below(cell as f64 - 0.5))
            .collect()
    }

    /// Where a canvas texel reads the lattice, corner aligned like the taps.
    fn step(self, texel: i64) -> LatticeStep {
        let one = 2 * (self.length - 1);
        let at = 2 * self.cells * (texel - self.origin) - (self.length - 1);
        let (cell, rest) = (at.div_euclid(one), at.rem_euclid(one));
        let inside = |cell: i64| cell.clamp(0, self.cells - 1) as u32;
        LatticeStep {
            low: inside(cell),
            high: inside(cell + 1),
            share: ((2 * i64::from(SHARE_ONE) * rest + one) / (2 * one)) as u32,
        }
    }
}

/// A drop shadow drawn this way.
#[derive(Debug, Clone)]
pub struct LatticeShadow {
    silhouette: Silhouette,
    /// Stored premultiplied colour.
    color: [u8; 4],
    /// Blur radius in canvas texels.
    radius: i64,
    /// End of the canvas, at which the last tiles are cut.
    end: [Option<i64>; 2],
}

/// The blurred cells of the tiles under a part of the canvas, and where each of its columns and rows reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatticeTables {
    /// Cells per row of `cells`.
    pub stride: u32,
    pub cells: Vec<[u8; 4]>,
    pub columns: Vec<LatticeStep>,
    pub rows: Vec<LatticeStep>,
}

impl LatticeShadow {
    /// `radius` in whole canvas texels, above 0.
    pub fn new(
        silhouette: Silhouette,
        color: [u8; 4],
        radius: u32,
        end: [Option<u32>; 2],
    ) -> Option<Self> {
        (radius > 0).then_some(Self {
            silhouette,
            color,
            radius: i64::from(radius),
            end: end.map(|end| end.map(i64::from)),
        })
    }

    fn axes(&self, axis: usize, texels: &Range<i32>) -> Vec<(i64, Axis)> {
        let tiles = i64::from(texels.start).div_euclid(TILE_TEXELS)
            ..ceil_div(i64::from(texels.end), TILE_TEXELS);
        tiles
            .map(|tile| (tile, Axis::new(tile, self.radius, self.end[axis])))
            .collect()
    }

    /// Bytes that [`Self::tables`] returns and works in, at most.
    pub fn table_bytes(columns: u32, rows: u32) -> usize {
        let cells = |texels: u32| (texels as usize / TILE_TEXELS as usize + 2) * MAX_CELLS as usize;
        2 * cells(columns) * cells(rows) * size_of::<[u8; 4]>()
            + (columns as usize + rows as usize) * size_of::<LatticeStep>()
    }

    /// What the given canvas texels read.
    pub fn tables(&self, columns: Range<i32>, rows: Range<i32>) -> LatticeTables {
        let (across, down) = (self.axes(0, &columns), self.axes(1, &rows));
        let width = |axes: &[(i64, Axis)]| axes.iter().map(|(_, axis)| axis.cells).sum::<i64>();
        let stride = width(&across) as usize;
        let mut cells = vec![[0_u8; 4]; stride * width(&down) as usize];
        let mut top = 0;
        for (_, y) in &down {
            let mut left = 0;
            for (_, x) in &across {
                self.blur_tile(*x, *y, &mut cells[top * stride + left..], stride);
                left += x.cells as usize;
            }
            top += y.cells as usize;
        }
        LatticeTables {
            stride: stride as u32,
            cells,
            columns: steps(&across, columns),
            rows: steps(&down, rows),
        }
    }

    fn blur_tile(&self, x: Axis, y: Axis, out: &mut [[u8; 4]], stride: usize) {
        let kernels = [x, y].map(Axis::weights);
        let [reach_x, reach_y] = kernels.each_ref().map(|kernel| kernel.len() as i64 / 2);
        let covered = self.coverage(x, y, reach_x, reach_y);
        let whole = 64 * (x.cells * y.cells) as u64;
        let stored =
            |ink: u8, part: u64| store_level((u64::from(ink) * part * 4096 / (255 * whole)) as u32);
        // Most tiles lie wholly inside or outside of the shape, and a blur keeps one value.
        if let Some(&part) = covered.first()
            && covered.iter().all(|other| *other == part)
        {
            let cell = self.color.map(|ink| stored(ink, part));
            for row in out.chunks_mut(stride).take(y.cells as usize) {
                row[..x.cells as usize].fill(cell);
            }
            return;
        }
        let width = (x.cells + 2 * reach_x) as usize;
        let mut done: Vec<(u8, Vec<u8>)> = Vec::new();
        for channel in 0..4 {
            let ink = self.color[channel];
            if !done.iter().any(|(known, _)| *known == ink) {
                let hard: Vec<u8> = covered.iter().map(|&part| stored(ink, part)).collect();
                done.push((ink, blurred(&hard, width, &kernels)));
            }
            let Some((_, plane)) = done.iter().find(|(known, _)| *known == ink) else {
                continue;
            };
            for (row, values) in plane.chunks_exact(x.cells as usize).enumerate() {
                for (cell, value) in out[row * stride..].iter_mut().zip(values) {
                    cell[channel] = *value;
                }
            }
        }
    }

    /// The part of each cell that the silhouette covers, out of `64 * cells * cells`, with the cells around the tile that the blur reads.
    fn coverage(&self, x: Axis, y: Axis, reach_x: i64, reach_y: i64) -> Vec<u64> {
        let taps: Vec<_> = (-reach_x..x.cells + reach_x).map(|k| x.taps(k)).collect();
        let mut known: Vec<(i64, Vec<Range<i64>>, Vec<u32>)> = Vec::new();
        let mut covered = Vec::with_capacity(taps.len() * (y.cells + 2 * reach_y) as usize);
        for cell in -reach_y..y.cells + reach_y {
            let mut sums = vec![0_u64; taps.len()];
            for (row, weight) in y.taps(cell) {
                let index = known.iter().position(|(known, ..)| *known == row);
                let index = index.unwrap_or_else(|| {
                    let spans = self.silhouette.spans(row);
                    let alike = known.last().filter(|(_, last, _)| *last == spans);
                    let line = match alike {
                        Some((.., line)) => line.clone(),
                        None => taps.iter().map(|taps| covered_part(taps, &spans)).collect(),
                    };
                    // One cell reads four rows, so older ones are done with.
                    if known.len() == 8 {
                        known.remove(0);
                    }
                    known.push((row, spans, line));
                    known.len() - 1
                });
                for (sum, part) in sums.iter_mut().zip(&known[index].2) {
                    *sum += u64::from(weight) * u64::from(*part);
                }
            }
            covered.extend(sums);
        }
        covered
    }
}

fn covered_part(taps: &[(i64, u32); 4], spans: &[Range<i64>]) -> u32 {
    let inside = |texel: &i64| spans.iter().any(|span| span.contains(texel));
    let hit = taps.iter().filter(|(texel, _)| inside(texel));
    hit.map(|(_, weight)| weight).sum()
}

/// Across and then down, each pass stored in bytes; the result loses the cells around the tile.
fn blurred(hard: &[u8], width: usize, [across, down]: &[Vec<u32>; 2]) -> Vec<u8> {
    let kept = width - (across.len() - 1);
    let mut half: Vec<u8> = Vec::with_capacity(hard.len() / width * kept);
    let mut before: &[u8] = &[];
    for row in hard.chunks_exact(width) {
        if row == before {
            half.extend_from_within(half.len() - kept..);
        } else {
            half.extend(row.windows(across.len()).map(|seen| weighted(seen, across)));
        }
        before = row;
    }
    let rows: Vec<&[u8]> = half.chunks_exact(kept).collect();
    let mut out = Vec::with_capacity((rows.len() + 1 - down.len()) * kept);
    let mut sums = vec![0_u32; kept];
    for seen in rows.windows(down.len()) {
        sums.fill(0);
        for (row, weight) in seen.iter().zip(down) {
            for (sum, value) in sums.iter_mut().zip(*row) {
                *sum += u32::from(*value) * weight;
            }
        }
        out.extend(sums.iter().map(|sum| store_sum(*sum)));
    }
    out
}

fn weighted(values: &[u8], weights: &[u32]) -> u8 {
    let parts = values.iter().zip(weights);
    store_sum(
        parts
            .map(|(value, weight)| u32::from(*value) * weight)
            .sum(),
    )
}

/// S1 for a sum of bytes with weights out of [`WEIGHT_ONE`].
fn store_sum(sum: u32) -> u8 {
    store_level(sum / (255 * (WEIGHT_ONE / 4096)))
}

fn steps(axes: &[(i64, Axis)], texels: Range<i32>) -> Vec<LatticeStep> {
    let mut found = Vec::with_capacity(texels.len());
    let mut first = 0;
    for (tile, axis) in axes {
        let start = i64::from(texels.start).max(tile * TILE_TEXELS);
        let end = i64::from(texels.end).min((tile + 1) * TILE_TEXELS);
        found.extend((start..end).map(|texel| {
            let step = axis.step(texel);
            LatticeStep {
                low: first + step.low,
                high: first + step.high,
                ..step
            }
        }));
        first += axis.cells as u32;
    }
    found
}

impl LatticeTables {
    /// The premultiplied colour of a texel, counted from the first one, in units; nothing is drawn where its alpha is 0.
    pub fn evaluate(&self, column: usize, row: usize) -> [f32; 4] {
        /// One over 255 bytes of 65,536 parts; the shader has the same digits.
        const PART_TO_UNIT: f32 = 5.983_839_20e-8;
        let (x, y) = (self.columns[column], self.rows[row]);
        let cell = |down: u32, across: u32| {
            self.cells[(down * self.stride + across) as usize].map(u32::from)
        };
        let corners = [
            cell(y.low, x.low),
            cell(y.low, x.high),
            cell(y.high, x.low),
            cell(y.high, x.high),
        ];
        std::array::from_fn(|channel| {
            let [a, b, c, d] = corners.map(|cell| cell[channel]);
            let top = a * (SHARE_ONE - x.share) + b * x.share;
            let bottom = c * (SHARE_ONE - x.share) + d * x.share;
            let sum = top * (SHARE_ONE - y.share) + bottom * y.share;
            (sum >> 8) as f32 * PART_TO_UNIT
        })
    }
}

#[cfg(test)]
mod tests;
