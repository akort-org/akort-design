//! The row version of the blur against the simple one, over random axes, radii and sizes.

use super::plan::MAX_BLUR_WORKERS;
use super::reference::evaluate_texel;
use super::rows::{Light, READS, divide_row, mix_rows, read_row};
use super::*;
use crate::raster::exact::FigmaRounding::{self, Export, Plugin};
use crate::raster::exact::row_chunks::most_threads_of;
use crate::raster::exact::sampled;

type Texel = [u8; 4];

/// xorshift64*, so that a failing case comes back.
pub(in crate::raster::exact) struct Random(pub u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub(in crate::raster::exact) fn below(&mut self, end: u64) -> u64 {
        (self.next() >> 16) % end
    }

    pub(in crate::raster::exact) fn unit(&mut self) -> f64 {
        self.below(1 << 24) as f64 / f64::from(1 << 24)
    }

    pub(in crate::raster::exact) fn pick<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len() as u64) as usize]
    }

    /// Premultiplied noise with flat and empty blocks, as designs have them.
    pub(in crate::raster::exact) fn picture(&mut self, [width, height]: [usize; 2]) -> Vec<Texel> {
        let blocks: Vec<Texel> = (0..16)
            .map(|_| {
                let alpha = self.pick(&[0, 0, 255, 255, self.0 as u8]);
                let ink = self.next().to_le_bytes();
                [
                    ink[0].min(alpha),
                    ink[1].min(alpha),
                    ink[2].min(alpha),
                    alpha,
                ]
            })
            .collect();
        let side = 1 + self.below(24) as usize;
        let noise = self.below(4) == 0;
        let mut picture = Vec::with_capacity(width * height);
        for y in 0..height {
            for x in 0..width {
                let block = blocks[(x / side * 7 + y / side * 3) % blocks.len()];
                picture.push(if noise {
                    block.map(|b| b ^ (self.next() as u8 & 3))
                } else {
                    block
                });
            }
        }
        picture
    }
}

struct Case {
    axis: ProgressiveAxis,
    axes: [PictureAxis; 2],
    seen: [Range<i32>; 2],
    table: ProgressiveTable,
    limits: BoxLimits,
    mode: FigmaRounding,
}

impl Case {
    fn random(random: &mut Random, longest: u64) -> Self {
        let size = [0, 1].map(|_| 1 + random.below(longest) as i32);
        // Around the seams of the tiles too, also left of the first one.
        let corner = [0, 1].map(|_| random.pick(&[-520, -30, 0, 3, 400, 500, 1020]));
        let seen = [0, 1].map(|dim: usize| corner[dim]..corner[dim] + size[dim]);
        let at = |random: &mut Random| {
            [0, 1].map(|dim: usize| f64::from(corner[dim]) + random.unit() * f64::from(size[dim]))
        };
        let (start, mut end) = (at(random), at(random));
        match random.below(5) {
            0 => end[0] = start[0],
            1 => end[1] = start[1],
            2 => {
                end = [
                    start[0] + 40.0,
                    start[1] + random.pick(&[-40.0, 1e-3, 40.0]),
                ]
            }
            _ => {}
        }
        let radii = [0.0, 1.5, 8.0, 40.0, 160.0, 900.0];
        let kernel = random.pick(&[BlurKernel::Tent, BlurKernel::Gaussian]);
        let axis =
            ProgressiveAxis::new(start, end, random.pick(&radii), random.pick(&radii), kernel);
        let axes = axis.picture_axes(&seen);
        let table = ProgressiveTable::new(&axis, &axes);
        let edges = [0, 1].map(|dim: usize| {
            let (low, high) = (f64::from(seen[dim].start), f64::from(seen[dim].end));
            let inset = random.unit() * (high - low) / 3.0 - 1.0;
            [low + inset, high - inset]
        });
        let limits = ProgressiveTable::box_limits(&axes, edges);
        let mode = random.pick(&[Export, Plugin]);
        Self {
            axis,
            axes,
            seen,
            table,
            limits,
            mode,
        }
    }

    fn plan(&self, limits: Option<&BoxLimits>, is_cut: bool) -> BlurPlan {
        BlurPlan::new(
            &self.axis,
            &self.table,
            limits,
            is_cut.then_some(&self.axes),
        )
    }

    /// Both stages as the renderer runs them.
    fn fast(
        &self,
        src: &[Texel],
        plan: &BlurPlan,
        limits: Option<&BoxLimits>,
        pass: usize,
    ) -> [Vec<Texel>; 2] {
        // What a stage leaves out keeps a colour that shows where it is read.
        let (mut across, mut out) = (vec![[7; 4]; src.len()], vec![[7; 4]; src.len()]);
        let Self { axis, table, .. } = self;
        blur_stage_into(
            src,
            &mut across,
            axis,
            table,
            plan,
            limits,
            (0, pass),
            self.mode,
        );
        blur_stage_into(
            &across,
            &mut out,
            axis,
            table,
            plan,
            limits,
            (1, pass),
            self.mode,
        );
        [across, out]
    }

    fn simple(&self, src: &[Texel], limits: Option<&BoxLimits>, pass: usize) -> [Vec<Texel>; 2] {
        let [width, height] = self.table.size;
        let mut nonzero = vec![0; (width + 1) * (height + 1)];
        let mut stage = |src: &[Texel], stage: usize| {
            let mut out = vec![[0; 4]; src.len()];
            let (axis, table, mode) = (&self.axis, &self.table, self.mode);
            match limits {
                None => reference::blur_pass_layer_into(
                    src,
                    &mut out,
                    &mut nonzero,
                    axis,
                    table,
                    stage,
                    pass,
                    mode,
                ),
                Some(limits) => reference::blur_pass_bg_into(
                    src, &mut out, axis, table, limits, stage, pass, mode,
                ),
            }
            out
        };
        let across = stage(src, 0);
        let out = stage(&across, 1);
        [across, out]
    }

    fn texels(&self, cells: &[Texel], sharp: SharpPicture<'_>, pass: usize) -> [Vec<Light>; 2] {
        let grid = ProgressiveSharpGrid::new(&self.axis, &self.axes, &self.seen);
        let from = SeenCells {
            cells,
            stride: self.table.size[0],
            axis: &self.axis,
            axes: &self.axes,
            grid: &grid,
            sharp: Some(sharp),
            seen: &self.seen,
            pass,
            mode: self.mode,
        };
        let mut buffers = from.row_buffers();
        let (mut rows, mut single) = (Vec::new(), Vec::new());
        for (row, y) in self.seen[1].clone().enumerate() {
            rows.extend_from_slice(from.read_row(row, &mut buffers));
            for (column, x) in self.seen[0].clone().enumerate() {
                single.push(evaluate_texel(
                    cells,
                    from.stride,
                    &self.axis,
                    &self.axes,
                    &grid,
                    column,
                    row,
                    [x, y],
                    pass,
                    self.mode,
                    |dx, dy| sharp.at(i64::from(x) + i64::from(dx), i64::from(y) + i64::from(dy)),
                ));
            }
        }
        [rows, single]
    }
}

fn check(seed: u64, count: usize, longest: u64) {
    let mut random = Random(seed);
    let mut most_threads = 0;
    for number in 0..count {
        let case = Case::random(&mut random, longest);
        let src = random.picture(case.table.size);
        let pass = random.below(PASS_COUNT as u64) as usize;
        let name = format!(
            "seed {seed:#x}, case {number}: {:?}, {:?}",
            case.axis, case.seen
        );
        for limits in [None, Some(&case.limits)] {
            let want = case.simple(&src, limits, pass);
            let whole = case.fast(&src, &case.plan(limits, false), limits, pass);
            assert!(whole == want, "all cells, {name}");

            let plan = case.plan(limits, true);
            let one = case.fast(&src, &plan.clone().on_workers(1), limits, pass);
            for workers in [2, 7, MAX_BLUR_WORKERS] {
                let threads = most_threads_of(|| {
                    let many = case.fast(&src, &plan.clone().on_workers(workers), limits, pass);
                    assert!(many == one, "{workers} threads, {name}");
                });
                assert!(threads > 0, "{workers} threads, {name}");
                most_threads = most_threads.max(threads);
            }
            let texels: Vec<Texel> = src.iter().copied().cycle().take(48 * 48).collect();
            let sharp = SharpPicture {
                texels: &texels,
                size: [48; 2],
                origin: [case.seen[0].start - 1, case.seen[1].start - 1],
                goes_on: limits.is_some(),
            };
            let [rows, single] = case.texels(&one[1], sharp, pass);
            assert!(rows == single, "rows of texels, {name}");
            let [_, uncut] = case.texels(&want[1], sharp, pass);
            assert!(single == uncut, "a cell that was left out is read, {name}");
        }
        let plan = case.plan(Some(&case.limits), true);
        let bound = BlurPlan::estimate_bytes(&case.axis, &case.axes).unwrap();
        assert!(plan.heap_bytes() <= bound, "bytes, {name}");
    }
    assert!(most_threads >= 2, "{most_threads}");
}

#[test]
fn rows_equal_the_simple_blur_for_small_pictures() {
    check(0x5eed, 10, 24);
}

#[test]
fn rows_equal_the_simple_blur_for_wide_pictures() {
    check(0xb10b, 1, 160);
}

/// More of the same for a release build.
#[test]
#[ignore = "takes long without optimisation"]
fn rows_equal_the_simple_blur_for_many_pictures() {
    for seed in 1..=8 {
        check(seed * 0x9e37_79b9, 60, 260);
    }
}

#[test]
fn row_reads_equal_the_sampler_for_every_share_and_byte() {
    for mode in [Export, Plugin] {
        for share in 0..256_u32 {
            // Pairs of bytes in all four channels; every byte meets each step of the other one.
            let near: Vec<Texel> = (0..256).map(|b| [b as u8, 255 - b as u8, 255, 0]).collect();
            let next: Vec<Texel> = (0..256).map(|b| [255, b as u8, b as u8, 77]).collect();
            for down in [0, 1, 128, 255, share] {
                let mut mixed = vec![[0; 4]; 256];
                mix_rows(&mut mixed, &near, &next, down);
                let mut out = vec![[0.0; 4]; 255];
                read_row(&mut out, &mixed, share, mode);
                for (at, read) in out.iter().enumerate() {
                    let want: Light = std::array::from_fn(|channel| {
                        let line = |at: usize| {
                            u32::from(near[at][channel]) * (256 - down)
                                + u32::from(next[at][channel]) * down
                        };
                        sampled(line(at) * (256 - share) + line(at + 1) * share, mode)
                    });
                    assert_eq!(*read, want, "{at} {share} {down} {mode:?}");
                }
            }
        }
    }
}

#[test]
fn division_equals_the_one_by_bits() {
    let mut random = Random(0xd1f);
    let check = |n: f32, d: f32| {
        let (got, want) = (div_exact(n, d), div_exact_by_bits(n, d));
        assert_eq!(got.to_bits(), want.to_bits(), "{n:e} / {d:e}");
    };
    for _ in 0..40_000 {
        let [n, d] = [0, 1].map(|_| {
            let exponent = 87 + random.below(80) as u32;
            f32::from_bits(exponent << 23 | (random.next() >> 41) as u32)
        });
        check(n, d);
        check(n.min(d), d);
        // Neighbours of simple quotients, where rounding could go either way.
        check(d, f32::from_bits(d.to_bits() + 1));
        check(f32::from_bits(d.to_bits() + 1), d);
    }
    for tiny in [0.0, -1.0, 1e-45, 1e-39, f32::MIN_POSITIVE, 1e-37] {
        for other in [1.0, 0.7, 3.0, 1e30, f32::MIN_POSITIVE, 0.0] {
            check(tiny, other);
            if tiny != 0.0 || other != 0.0 {
                check(other, tiny);
            }
        }
    }
    // Sums of a blur against the reference of a whole store.
    for _ in 0..20_000 {
        let weight = (1.0 + random.unit() * 4_000.0) as f32;
        let sum = (random.unit() as f32) * weight;
        let mut out = [[0; 4]];
        divide_row(&mut out, &[[sum, 0.0, weight, weight * 0.5]], &[weight]);
        let want = [sum, 0.0, weight, weight * 0.5].map(|sum| {
            let part = (sum * LEVEL_SLACK).min(weight);
            crate::raster::exact::store(div_exact_by_bits(part, weight))
        });
        assert_eq!(out[0], want);
    }
}

/// Texels read by both stages for a box of 400 x 300 texels.
fn reads_of(end: [f64; 2], src: Texel, is_boxed: bool) -> (usize, usize, usize) {
    let seen = [0..400, 0..300];
    let axis = ProgressiveAxis::new([0.0, 0.0], end, 0.0, 80.0, BlurKernel::Gaussian);
    let axes = axis.picture_axes(&seen);
    let table = ProgressiveTable::new(&axis, &axes);
    let edges = [[0.0, 400.0], [0.0, 300.0]];
    let limits = ProgressiveTable::box_limits(&axes, edges);
    let case = Case {
        axis,
        axes,
        seen,
        table,
        limits,
        mode: Export,
    };
    let limits = is_boxed.then_some(&case.limits);
    let plan = case.plan(limits, true).on_workers(1);
    let src = vec![src; case.table.size[0] * case.table.size[1]];
    READS.set(0);
    case.fast(&src, &plan, limits, 0);
    let kept = |stage: usize| {
        let cells = |runs: &[super::plan::Run]| -> usize {
            runs.iter().map(|run| run.kept[stage].len()).sum()
        };
        cells(&plan.columns) * cells(&plan.rows)
    };
    (
        READS.get(),
        kept(0) + kept(1),
        case.table.size[0] * case.table.size[1],
    )
}

#[test]
fn a_blur_reads_no_more_than_its_taps() {
    let ink = [200, 100, 50, 255];
    for is_boxed in [false, true] {
        // The taps of a level stage are read once per row, not once per tap.
        let (upright, kept, table) = reads_of([400.0, 0.0], ink, is_boxed);
        let taps = 2 * MAX_TAPS;
        assert!(
            upright <= kept * (taps + 1) / 2 + 2 * table,
            "upright: {upright} for {kept}"
        );
        let (slanted, kept, _) = reads_of([400.0, 300.0], ink, is_boxed);
        // Radii grow from 0 along the axis, so a cell has far fewer taps than the longest one.
        assert!(
            slanted <= kept * taps * 6 / 10,
            "slanted: {slanted} for {kept}"
        );
        assert!(
            kept < 2 * table * 9 / 10,
            "{kept} cells kept out of 2 x {table}"
        );
    }
}

#[test]
fn the_sharp_picture_is_read_past_the_ends_of_the_canvas_coordinates() {
    let texels = [[1; 4], [2; 4]];
    for (first, columns) in [(i32::MIN, [1, 1, 2, 2]), (i32::MAX - 1, [1, 1, 2, 2])] {
        let mut picture = SharpPicture {
            texels: &texels,
            size: [2, 1],
            origin: [first, 0],
            goes_on: true,
        };
        let read = |picture: &SharpPicture<'_>| {
            let around = i64::from(first) - 1..=i64::from(first) + 2;
            around.map(|x| picture.at(x, 0)[0]).collect::<Vec<u8>>()
        };
        assert_eq!(read(&picture), columns);
        picture.goes_on = false;
        assert_eq!(read(&picture), [0, 1, 2, 0]);
    }
}
