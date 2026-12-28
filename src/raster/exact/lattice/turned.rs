//! Turned background blurs: upright 512-tile L1 lattice with rotated separable tent passes.

use std::ops::Range;

use super::canvas::divided;
use super::{
    FigmaRounding, Lattice, PASS_COUNT, PictureAxis, PictureCells, SAMPLE_OFFSETS_SIXTEENTHS,
    SHARE_ONE,
};
use crate::ir::Transform2D;
use crate::raster::exact::sampler::sampled;

/// One tile's range and offset inside a packed cell table (`PictureAxis` or `CanvasAxis`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TilePartSpan {
    pub tile: i64,
    pub offset: i32,
    pub table: Range<i32>,
}

/// Angles whose smaller axis projection stays below this use paired bilinear taps.
const PAIRED_AXIS_THRESHOLD: f64 = 0.01;

/// One rotated blur tap: normalized weight and distance in lattice cells along the blur axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurnedTap {
    pub weight: f32,
    pub dist: f32,
}

/// Local box of a turned glass mapped into canvas pixels along its `(u, v)` axes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurnedBox {
    origin: [f64; 2],
    inv_u: [f64; 2],
    inv_v: [f64; 2],
    size: [f64; 2],
}

/// Per-column and per-row local-axis coordinates in lattice cells for one turned blur pass.
#[derive(Debug, Clone)]
pub struct TurnedPassCoords {
    pub columns: Vec<[f32; PASS_COUNT]>,
    pub rows: Vec<[f32; PASS_COUNT]>,
    pub box_len: f32,
}

/// Canvas-space blur axes, L1 margin factor, tap mode, and local box of a turned glass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurnedAxes {
    pub u_dir: [f64; 2],
    pub v_dir: [f64; 2],
    pub l1_x: f64,
    pub l1_y: f64,
    pub l1: f64,
    pub is_paired: bool,
    pub box_uv: Option<TurnedBox>,
}

impl TurnedAxes {
    /// Derives rotated blur axes from `viewport` and `node` transforms and local `bounds`.
    pub fn from_transform(vp: Transform2D, ts: Transform2D, bounds: [f32; 4]) -> Option<Self> {
        let a = f64::from(vp.m00) * f64::from(ts.m00) + f64::from(vp.m01) * f64::from(ts.m10);
        let b = f64::from(vp.m00) * f64::from(ts.m01) + f64::from(vp.m01) * f64::from(ts.m11);
        let tx = f64::from(vp.m00) * f64::from(ts.m02)
            + f64::from(vp.m01) * f64::from(ts.m12)
            + f64::from(vp.m02);
        let c = f64::from(vp.m10) * f64::from(ts.m00) + f64::from(vp.m11) * f64::from(ts.m10);
        let d = f64::from(vp.m10) * f64::from(ts.m01) + f64::from(vp.m11) * f64::from(ts.m11);
        let ty = f64::from(vp.m10) * f64::from(ts.m02)
            + f64::from(vp.m11) * f64::from(ts.m12)
            + f64::from(vp.m12);
        let len_u = a.hypot(c);
        let len_v = b.hypot(d);
        if !len_u.is_finite() || !len_v.is_finite() || len_u <= 1e-9 || len_v <= 1e-9 {
            return None;
        }
        let u_dir = [a / len_u, c / len_u];
        let v_dir = [b / len_v, d / len_v];
        let det = u_dir[0] * v_dir[1] - u_dir[1] * v_dir[0];
        if !det.is_finite() || det.abs() <= 1e-9 {
            return None;
        }
        let l1_x = u_dir[0].abs() + v_dir[0].abs();
        let l1_y = u_dir[1].abs() + v_dir[1].abs();
        let l1 = l1_x.max(l1_y).max(1.0);
        let is_paired = u_dir[0].abs().min(u_dir[1].abs()) < PAIRED_AXIS_THRESHOLD
            && v_dir[0].abs().min(v_dir[1].abs()) < PAIRED_AXIS_THRESHOLD;
        let [bx0, by0, bx1, by1] = bounds.map(f64::from);
        let w_px = (bx1 - bx0) * len_u;
        let h_px = (by1 - by0) * len_v;
        let box_uv = (w_px > 0.0 && h_px > 0.0).then(|| TurnedBox {
            origin: [a * bx0 + b * by0 + tx, c * bx0 + d * by0 + ty],
            inv_u: [v_dir[1] / det, -v_dir[0] / det],
            inv_v: [-u_dir[1] / det, u_dir[0] / det],
            size: [w_px, h_px],
        });
        Some(Self {
            u_dir,
            v_dir,
            l1_x,
            l1_y,
            l1,
            is_paired,
            box_uv,
        })
    }

    /// Extra lattice cells needed around `part.read` along canvas X and Y for both rotated passes.
    pub fn reach_xy(&self, lattice: Lattice) -> [i64; 2] {
        let r = lattice.tent().reach() as f64;
        [
            (r * self.l1_x).ceil() as i64 + 2,
            (r * self.l1_y).ceil() as i64 + 2,
        ]
    }

    /// Number of taps produced by [`Self::taps`], computed without allocating.
    pub fn tap_count(&self, lattice: Lattice) -> usize {
        let reach = lattice.reach();
        if self.is_paired {
            reach.div_ceil(2) + 1
        } else {
            reach + 1
        }
    }

    /// Host bytes for [`Self::taps`], or `None` on overflow.
    pub fn taps_bytes(&self, lattice: Lattice) -> Option<usize> {
        self.tap_count(lattice).checked_mul(size_of::<TurnedTap>())
    }

    /// Host bytes for both axes of [`Self::part_bounds_of`], or `None` on overflow.
    pub fn bounds_bytes(cells: [u32; 2]) -> Option<usize> {
        (cells[0] as usize)
            .checked_add(cells[1] as usize)?
            .checked_mul(size_of::<[i32; 4]>())
    }

    /// Host bytes for one pass of [`Self::pass_coords_of`], or `None` on overflow.
    pub fn coords_bytes(&self, cells: [u32; 2]) -> Option<usize> {
        if self.box_uv.is_none() {
            return Some(0);
        }
        (cells[0] as usize)
            .checked_add(cells[1] as usize)?
            .checked_mul(size_of::<[f32; PASS_COUNT]>())
    }

    /// Peak host staging bytes for taps, bounds, and one pass of coordinates.
    pub fn staging_bytes(&self, lattice: Lattice, cells: [u32; 2]) -> Option<usize> {
        self.taps_bytes(lattice)?
            .checked_add(Self::bounds_bytes(cells)?)?
            .checked_add(self.coords_bytes(cells)?)
    }

    /// Tap list shared by Pass 1 (`u`) and Pass 2 (`v`), entry 0 being the center tap.
    pub fn taps(&self, lattice: Lattice) -> Vec<TurnedTap> {
        if self.is_paired {
            let tent = lattice.tent();
            let mut out = Vec::with_capacity(tent.taps.len() + 1);
            out.push(TurnedTap {
                weight: tent.middle as f32,
                dist: 0.0,
            });
            for (idx, tap) in tent.taps.iter().enumerate() {
                let dist = (2 * idx + 1) as f64 + f64::from(tap.share) / f64::from(SHARE_ONE);
                out.push(TurnedTap {
                    weight: tap.weight as f32,
                    dist: dist as f32,
                });
            }
            return out;
        }
        let weights = lattice.unpaired_weights();
        weights
            .into_iter()
            .enumerate()
            .map(|(cell, weight)| TurnedTap {
                weight: weight as f32,
                dist: cell as f32,
            })
            .collect()
    }

    /// Precomputes local `u` (`pass_idx == 0`) or `v` (`pass_idx == 1`) coordinates in cells.
    pub fn pass_coords(
        &self,
        axes: &[PictureAxis; 2],
        lattice: Lattice,
        pass_idx: usize,
    ) -> Option<TurnedPassCoords> {
        let spans = axes.each_ref().map(picture_spans);
        self.pass_coords_of(
            [&spans[0], &spans[1]],
            axes.each_ref().map(|a| a.cells),
            lattice,
            pass_idx,
        )
    }

    /// Precomputes local `u`/`v` coordinates from generic tile spans (`PictureAxis` or `CanvasAxis`).
    pub fn pass_coords_of(
        &self,
        parts: [&[TilePartSpan]; 2],
        cells: [u32; 2],
        lattice: Lattice,
        pass_idx: usize,
    ) -> Option<TurnedPassCoords> {
        let uv = self.box_uv?;
        let inv = if pass_idx == 0 { uv.inv_u } else { uv.inv_v };
        let box_len = (uv.size[pass_idx] / lattice.cell_texels()) as f32;
        let cell_texels = lattice.cell_texels();
        let build = |axis: usize| {
            let mut coords = vec![[0.0_f32; PASS_COUNT]; cells[axis] as usize];
            for part in parts[axis] {
                for pass in 0..PASS_COUNT {
                    let sixteenths = SAMPLE_OFFSETS_SIXTEENTHS[pass][axis];
                    let [scale, shift] = lattice.placement(part.tile, sixteenths, 1);
                    for cell in part.table.clone() {
                        let canvas = (f64::from(cell - part.offset) + 0.5 - shift) / scale;
                        let delta = canvas - uv.origin[axis];
                        coords[cell as usize][pass] = ((delta * inv[axis]) / cell_texels) as f32;
                    }
                }
            }
            coords
        };
        Some(TurnedPassCoords {
            columns: build(0),
            rows: build(1),
            box_len,
        })
    }

    /// Per-cell `[table.start, table.end, part.offset, 0]` for tile-local snapping and bounds clipping.
    pub fn part_bounds(axis: &PictureAxis) -> Vec<[i32; 4]> {
        Self::part_bounds_of(axis.cells, &picture_spans(axis))
    }

    /// Per-cell `[table.start, table.end, part.offset, 0]` from generic tile spans.
    pub fn part_bounds_of(cells: u32, parts: &[TilePartSpan]) -> Vec<[i32; 4]> {
        let mut bounds = vec![[0_i32; 4]; cells as usize];
        for part in parts {
            for cell in part.table.clone() {
                bounds[cell as usize] = [part.table.start, part.table.end, part.offset, 0];
            }
        }
        bounds
    }
}

pub(crate) fn picture_spans(axis: &PictureAxis) -> Vec<TilePartSpan> {
    axis.parts
        .iter()
        .map(|part| TilePartSpan {
            tile: part.tile(),
            offset: part.offset,
            table: part.table(),
        })
        .collect()
}

fn sample_turned(
    src: &PictureCells,
    fx: f32,
    fy: f32,
    xb: [i32; 4],
    yb: [i32; 4],
    weighed: bool,
    mode: FigmaRounding,
) -> [f32; 4] {
    let qx = (fx * 256.0 - 0.5).ceil() as i32;
    let qy = (fy * 256.0 - 0.5).ceil() as i32;
    let (ix, sx) = ((qx >> 8) + xb[2], (qx & 255) as u32);
    let (iy, sy) = ((qy >> 8) + yb[2], (qy & 255) as u32);
    let width = src.width();
    let cells = src.cells();
    let get = |x: i32, y: i32| -> [u32; 4] {
        if x < xb[0] || x >= xb[1] || y < yb[0] || y >= yb[1] {
            return [0; 4];
        }
        let [r, g, b, a] = cells[y as usize * width + x as usize].map(u32::from);
        if weighed {
            [r * a, g * a, b * a, a]
        } else {
            [r, g, b, a]
        }
    };
    let c00 = get(ix, iy);
    let c10 = get(ix + 1, iy);
    let c01 = get(ix, iy + 1);
    let c11 = get(ix + 1, iy + 1);
    let parts = std::array::from_fn(|ch| {
        let top = c00[ch] * (SHARE_ONE - sx) + c10[ch] * sx;
        let bot = c01[ch] * (SHARE_ONE - sx) + c11[ch] * sx;
        let p = top * (SHARE_ONE - sy) + bot * sy;
        if weighed && ch < 3 {
            (p + 127) / 255
        } else {
            p
        }
    });
    parts.map(|p| sampled(p, mode))
}

#[allow(clippy::too_many_arguments)]
fn blur_turned_pass(
    src: &PictureCells,
    taps: &[TurnedTap],
    dir: [f32; 2],
    coords: Option<&TurnedPassCoords>,
    x_bounds: &[[i32; 4]],
    y_bounds: &[[i32; 4]],
    pass: usize,
    is_second: bool,
    mode: FigmaRounding,
) -> PictureCells {
    let size = src.size();
    let [cols, rows] = size;
    let is_boxed = coords.is_some();
    let box_len = coords.map_or(0.0, |c| c.box_len);
    let weighed = !is_boxed && is_second;
    let mut out = vec![[0_u8; 4]; cols * rows];
    let w0 = taps[0].weight;
    for row in 0..rows {
        let yb = y_bounds[row];
        let ly = (row as i32 - yb[2]) as f32;
        let row_coord = coords.map_or(0.0, |c| c.rows[row][pass]);
        for col in 0..cols {
            let xb = x_bounds[col];
            let lx = (col as i32 - xb[2]) as f32;
            let coord = coords.map_or(0.0, |c| c.columns[col][pass] + row_coord);
            let (fx0, fy0) = if is_boxed {
                let delta = coord.clamp(0.0, box_len) - coord;
                (lx + delta * dir[0], ly + delta * dir[1])
            } else {
                (lx, ly)
            };
            let mut sum = sample_turned(src, fx0, fy0, xb, yb, weighed, mode).map(|v| v * w0);
            let mut weight = w0;
            for tap in &taps[1..] {
                let dist = tap.dist;
                let dx = dist * dir[0];
                let dy = dist * dir[1];
                let c_neg = coord - dist;
                if !is_boxed || (c_neg >= 0.0 && c_neg <= box_len) {
                    let v = sample_turned(src, lx - dx, ly - dy, xb, yb, weighed, mode);
                    for ch in 0..4 {
                        sum[ch] += v[ch] * tap.weight;
                    }
                    weight += tap.weight;
                }
                let c_pos = coord + dist;
                if !is_boxed || (c_pos >= 0.0 && c_pos <= box_len) {
                    let v = sample_turned(src, lx + dx, ly + dy, xb, yb, weighed, mode);
                    for ch in 0..4 {
                        sum[ch] += v[ch] * tap.weight;
                    }
                    weight += tap.weight;
                }
            }
            out[row * cols + col] = if is_boxed {
                divided(&sum, weight)
            } else if !is_second {
                let [r, g, b, _] = divided(&sum, sum[3]);
                [r, g, b, divided(&[sum[3]; 4], 1.0)[3]]
            } else {
                divided(&sum, sum[3])
            };
        }
    }
    PictureCells::from_raw(size, out)
}

impl PictureCells {
    /// Separable 2-pass rotated tent blur along `turned.u_dir` then `turned.v_dir` matching `turned_glass.wgsl`.
    pub fn blurred_turned(
        self,
        lattice: Lattice,
        axes: &[PictureAxis; 2],
        turned: &TurnedAxes,
        pass: usize,
        mode: FigmaRounding,
    ) -> Self {
        let spans = axes.each_ref().map(picture_spans);
        self.blurred_turned_spans(lattice, [&spans[0], &spans[1]], turned, pass, mode)
    }

    /// Same as [`Self::blurred_turned`], taking generic tile spans (`PictureAxis` or `CanvasAxis`).
    pub fn blurred_turned_spans(
        self,
        lattice: Lattice,
        parts: [&[TilePartSpan]; 2],
        turned: &TurnedAxes,
        pass: usize,
        mode: FigmaRounding,
    ) -> Self {
        let cells = self.size().map(|n| n as u32);
        let taps = turned.taps(lattice);
        let x_bounds = TurnedAxes::part_bounds_of(cells[0], parts[0]);
        let y_bounds = TurnedAxes::part_bounds_of(cells[1], parts[1]);
        let u_coords = turned.pass_coords_of(parts, cells, lattice, 0);
        let pass1 = blur_turned_pass(
            &self,
            &taps,
            turned.u_dir.map(|v| v as f32),
            u_coords.as_ref(),
            &x_bounds,
            &y_bounds,
            pass,
            false,
            mode,
        );
        drop(u_coords);
        drop(self);
        let v_coords = turned.pass_coords_of(parts, cells, lattice, 1);
        blur_turned_pass(
            &pass1,
            &taps,
            turned.v_dir.map(|v| v as f32),
            v_coords.as_ref(),
            &x_bounds,
            &y_bounds,
            pass,
            true,
            mode,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::BlurKernel;

    fn rot(deg: f64, scale: f64, tx: f64, ty: f64) -> Transform2D {
        let r = deg.to_radians();
        let (c, s) = (r.cos() * scale, r.sin() * scale);
        Transform2D {
            m00: c as f32,
            m01: (-s) as f32,
            m02: tx as f32,
            m10: s as f32,
            m11: c as f32,
            m12: ty as f32,
        }
    }

    #[test]
    fn turned_lattice_matches_measured_l1_inside_counts() {
        let cases: [(f64, f64, [i64; 4]); 8] = [
            (0.1, 8.0, [241, 228, 216, 205]),
            (5.0, 8.0, [240, 225, 213, 201]),
            (15.0, 8.0, [238, 222, 208, 196]),
            (20.0, 8.0, [237, 221, 206, 194]),
            (45.0, 8.0, [235, 218, 202, 189]),
            (20.0, 4.0, [246, 237, 229, 221]),
            (20.0, 16.0, [221, 194, 171, 128]),
            (20.0, 32.0, [194, 128, 85, 64]),
        ];
        for (deg, radius_des, expected) in cases {
            let r = deg.to_radians();
            let l1 = r.cos().abs() + r.sin().abs();
            for (idx, want) in expected.into_iter().enumerate() {
                let scale = (idx + 1) as f64;
                let lat = Lattice::of_turned_glass(BlurKernel::Tent, radius_des * 2.0 * scale, l1);
                assert_eq!(lat.inside(), want, "deg={deg} r={radius_des} scale={scale}");
                assert_eq!(lat.per_cell(), 2);
            }
        }
    }

    #[test]
    fn turned_axes_switches_paired_mode_and_handles_reflection() {
        let vp = Transform2D {
            m00: 2.0,
            m01: 0.0,
            m02: 0.0,
            m10: 0.0,
            m11: 2.0,
            m12: 0.0,
        };
        let bounds = [0.0, 0.0, 140.0, 140.0];
        let near_axis = TurnedAxes::from_transform(vp, rot(0.1, 1.0, 40.0, 40.0), bounds).unwrap();
        assert!(near_axis.is_paired);
        assert!(near_axis.box_uv.is_some());

        let oblique = TurnedAxes::from_transform(vp, rot(20.0, 1.0, 40.0, 40.0), bounds).unwrap();
        assert!(!oblique.is_paired);
        assert!(oblique.box_uv.is_some());

        let mut mirrored = rot(20.0, 1.0, 40.0, 40.0);
        mirrored.m00 = -mirrored.m00;
        mirrored.m10 = -mirrored.m10;
        let refl = TurnedAxes::from_transform(vp, mirrored, bounds).unwrap();
        assert!(!refl.is_paired);
        assert!(refl.box_uv.is_some());
    }

    #[test]
    fn flat_opaque_cells_stay_exact_under_turned_uv_box() {
        let vp = Transform2D {
            m00: 2.0,
            m01: 0.0,
            m02: 0.0,
            m10: 0.0,
            m11: 2.0,
            m12: 0.0,
        };
        let bounds = [0.0, 0.0, 100.0, 80.0];
        let turned = TurnedAxes::from_transform(vp, rot(20.0, 1.0, 50.0, 50.0), bounds).unwrap();
        let lattice = Lattice::of_turned_glass(BlurKernel::Tent, 16.0, turned.l1);
        let reach = turned.reach_xy(lattice);
        let axes = [
            PictureAxis::with_reach(lattice, 0, 40..300, reach[0]),
            PictureAxis::with_reach(lattice, 1, 40..300, reach[1]),
        ];
        let flat = [93_u8, 142, 201, 255];
        let size = axes.each_ref().map(|a| a.cells as usize);
        let cells = PictureCells::from_raw(size, vec![flat; size[0] * size[1]]);
        let blurred = cells.blurred_turned(lattice, &axes, &turned, 0, FigmaRounding::Export);
        let part_x = &axes[0].parts[0];
        let part_y = &axes[1].parts[0];
        for row in part_y.shown() {
            for col in part_x.shown() {
                let px = blurred.cells()[row as usize * size[0] + col as usize];
                assert_eq!(px, flat, "flat mismatch at ({col}, {row})");
            }
        }
    }

    #[test]
    fn turned_blur_is_invariant_to_tile_packing_and_crops() {
        let vp = Transform2D {
            m00: 2.0,
            m01: 0.0,
            m02: 0.0,
            m10: 0.0,
            m11: 2.0,
            m12: 0.0,
        };
        let deg = 30.1297_f64;
        let bounds = [0.0, 0.0, 260.0, 260.0];
        let turned = TurnedAxes::from_transform(vp, rot(deg, 1.0, 120.0, 120.0), bounds).unwrap();
        let lattice = Lattice::of_turned_glass(BlurKernel::Tent, 16.0, turned.l1);
        let reach = turned.reach_xy(lattice);

        let eval = |sx: std::ops::Range<i32>, sy: std::ops::Range<i32>| {
            let axes = [
                PictureAxis::with_reach(lattice, 0, sx, reach[0]),
                PictureAxis::with_reach(lattice, 1, sy, reach[1]),
            ];
            let size = axes.each_ref().map(|a| a.cells as usize);
            let mut raw = vec![[0_u8, 0, 0, 255]; size[0] * size[1]];
            for py in &axes[1].parts {
                for row in py.table() {
                    let cy_lat = row - py.offset;
                    for px in &axes[0].parts {
                        for col in px.table() {
                            let cx_lat = col - px.offset;
                            if (px.tile() == 1 && cx_lat >= 28) || (py.tile() == 1 && cy_lat == 40)
                            {
                                raw[row as usize * size[0] + col as usize] = [255, 255, 255, 255];
                            }
                        }
                    }
                }
            }
            let cells = PictureCells::from_raw(size, raw);
            let out = cells.blurred_turned(lattice, &axes, &turned, 0, FigmaRounding::Export);
            (axes, out)
        };

        let (multi_axes, multi) = eval(300..660, 300..660);
        let (tile1_axes, tile1) = eval(512..660, 512..660);
        let (crop_axes, crop) = eval(540..660, 540..660);

        let mx = multi_axes[0].parts.iter().find(|p| p.tile() == 1).unwrap();
        let my = multi_axes[1].parts.iter().find(|p| p.tile() == 1).unwrap();
        let tx = &tile1_axes[0].parts[0];
        let ty = &tile1_axes[1].parts[0];
        let cx_p = &crop_axes[0].parts[0];
        let cy_p = &crop_axes[1].parts[0];

        let mut checked = 0_usize;
        for row in cy_p.shown() {
            let lat_y = row - cy_p.offset;
            for col in cx_p.shown() {
                let lat_x = col - cx_p.offset;
                let p_multi = multi.cells()
                    [(lat_y + my.offset) as usize * multi.width() + (lat_x + mx.offset) as usize];
                let p_tile1 = tile1.cells()
                    [(lat_y + ty.offset) as usize * tile1.width() + (lat_x + tx.offset) as usize];
                let p_crop = crop.cells()[row as usize * crop.width() + col as usize];
                assert_eq!(
                    p_multi, p_tile1,
                    "tile packing changed cell ({lat_x}, {lat_y})"
                );
                assert_eq!(
                    p_multi, p_crop,
                    "crop packing changed cell ({lat_x}, {lat_y})"
                );
                checked += 1;
            }
        }
        assert!(checked > 100);
    }
}
