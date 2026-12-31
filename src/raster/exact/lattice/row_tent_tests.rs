//! The blur over whole rows against the one cell by cell, over random pictures, sizes and radii.

use super::reference::CanvasByCells;
use super::row_tent::{LOOKS, RowTent, Weights, mixed_look, on_workers, read_cells, weighed_look};
use super::*;
use crate::raster::exact::FigmaRounding::{Export, Plugin};
use crate::raster::exact::progressive_blur::reference_tests::Random;
use crate::raster::exact::row_chunks::most_threads_of;
use crate::raster::exact::sampler::linear_read;

const RADII: [f64; 11] = [0.1, 1.0, 1.7, 2.5, 4.0, 5.3, 8.0, 16.0, 36.0, 100.0, 700.0];
const KERNELS: [BlurKernel; 2] = [BlurKernel::Tent, BlurKernel::Gaussian];
const MODES: [FigmaRounding; 2] = [Export, Plugin];

fn lattices() -> impl Iterator<Item = (Lattice, FigmaRounding, bool)> {
    let of_kernel = |kernel| RADII.map(|radius| Lattice::of(kernel, radius));
    let lattices = KERNELS.into_iter().flat_map(of_kernel);
    lattices.flat_map(|lattice| {
        let modes = MODES.into_iter();
        modes.flat_map(move |mode| [false, true].map(|is_opaque| (lattice, mode, is_opaque)))
    })
}

fn all_cells(count: usize) -> Vec<Range<usize>> {
    std::iter::once(0..count).collect()
}

fn steps_of(axes: &[PictureAxis; 2]) -> [&[CanvasStep]; 2] {
    axes.each_ref().map(|axis| axis.steps.as_slice())
}

/// Whether both tables have the same cells where a texel reads them.
fn is_same_where_read(found: &PictureCells, want: &[[u8; 4]], steps: [&[CanvasStep]; 2]) -> bool {
    let [columns, rows] = steps.map(read_cells);
    let width = found.width();
    rows.into_iter().flatten().all(|y| {
        let row = y * width;
        columns.iter().all(|columns| {
            let cells = row + columns.start..row + columns.end;
            found.cells()[cells.clone()] == want[cells]
        })
    })
}

#[test]
fn a_look_in_shifts_is_that_of_the_sampler_for_all_it_can_read() {
    for mixed in 0..=255 * 256 {
        assert_eq!(
            u32::from(mixed_look(mixed as u16)),
            linear_read(mixed * 256)
        );
    }
    for mixed in 0..=255 * 255 * 256 {
        let want = linear_read((mixed * 256 + 127) / 255);
        assert!(u32::from(weighed_look(mixed)) == want, "{mixed}");
    }
}

#[test]
fn whole_rows_give_the_bytes_of_single_cells() {
    let mut random = Random(0x7E27);
    let mut most_threads = [0; 3];
    let sizes = [
        [0, 0],
        [0, 5],
        [5, 0],
        [1, 1],
        [2, 1],
        [1, 2],
        [2, 40],
        [40, 2],
        [9, 7],
        [70, 61],
        [290, 3],
    ];
    for (lattice, mode, is_opaque) in lattices() {
        for size in sizes {
            let cells = PictureCells::from_raw(size, random.picture(size));
            let want = cells.clone().blurred_by_cells(lattice, is_opaque, mode);
            let modes: &[bool] = if is_opaque { &[true, false] } else { &[false] };
            for &cache_products in modes {
                for (workers, most) in [1, 3, 16].into_iter().zip(&mut most_threads) {
                    let threads = most_threads_of(|| {
                        let tent = RowTent::new(&lattice.tent(), mode);
                        let all = size.map(all_cells);
                        let weights = [Weights::Same(1.0); 2];
                        let opts = BlurOptions {
                            max_workers: workers,
                            cache_products,
                        };
                        let blur = || {
                            cells
                                .clone()
                                .blurred_by(&tent, all, is_opaque, weights, opts)
                        };
                        let found = on_workers(workers, blur);
                        assert!(
                            found.cells() == want.cells(),
                            "{lattice:?} {mode:?} {is_opaque} cache={cache_products} {size:?} {workers}"
                        );
                    });
                    let has_rows = size[0] > 0 && size[1] > 1;
                    assert_eq!(threads > 0, workers > 1 && has_rows, "{size:?} {workers}");
                    *most = threads.max(*most);
                }
            }
        }
    }
    assert!(
        most_threads[1..].iter().all(|most| *most >= 2),
        "{most_threads:?}"
    );
}

#[test]
fn a_large_table_goes_to_several_threads_by_itself() {
    let mut random = Random(0x1A26E);
    let (lattice, size) = (Lattice::new(36.0), [260, 200]);
    let cells = PictureCells::from_raw(size, random.picture(size));
    for is_opaque in [false, true] {
        let want = cells.clone().blurred_by_cells(lattice, is_opaque, Export);
        let threads = most_threads_of(|| {
            let tent = RowTent::new(&lattice.tent(), Export);
            let weights = [Weights::Same(1.0); 2];
            let found = (cells.clone()).blurred_by(
                &tent,
                size.map(all_cells),
                is_opaque,
                weights,
                BlurOptions::full(is_opaque),
            );
            assert!(found.cells() == want.cells(), "{is_opaque}");
        });
        assert!(threads >= 2, "{threads}");
        let single_threads = most_threads_of(|| {
            let tent = RowTent::new(&lattice.tent(), Export);
            let weights = [Weights::Same(1.0); 2];
            let found = (cells.clone()).blurred_by(
                &tent,
                size.map(all_cells),
                is_opaque,
                weights,
                BlurOptions::SINGLE,
            );
            assert!(found.cells() == want.cells(), "single {is_opaque}");
        });
        assert_eq!(single_threads, 0, "max_workers=1 must stay on one thread");
    }
}

/// Two axes over a random window, which may lie at negative texels and cross a tile.
fn random_axes(random: &mut Random, lattice: Lattice) -> [PictureAxis; 2] {
    [0, 1].map(|axis| {
        let start = random.pick(&[-700, -40, 0, 3, 470, 511, 1000]);
        let count = random.pick(&[1, 2, 30, 90, 160]);
        PictureAxis::new(lattice, axis, start..start + count)
    })
}

#[test]
fn the_cells_that_texels_read_are_those_of_the_whole_table() {
    let mut random = Random(0xAB1E);
    for (lattice, mode, is_opaque) in lattices() {
        let axes = random_axes(&mut random, lattice);
        let size = axes.each_ref().map(|axis| axis.cells as usize);
        let cells = PictureCells::from_raw(size, random.picture(size));
        let want = cells.clone().blurred_by_cells(lattice, is_opaque, mode);
        let found = cells.blurred(lattice, steps_of(&axes), is_opaque, mode);
        assert!(is_same_where_read(&found, want.cells(), steps_of(&axes)));
        // The rows of texels between them, too.
        let mut mixed = vec![[0; 4]; found.width()];
        let mut line = vec![[0.0; 4]; axes[0].steps.len()];
        for y in &axes[1].steps {
            let row = (axes[0].steps.as_slice(), y);
            let seen = found.read_row(&mut line, &mut mixed, row, 2, mode);
            for (at, (x, color)) in axes[0].steps.iter().zip(&line).enumerate() {
                let color = if seen.contains(&at) { *color } else { [0.0; 4] };
                assert_eq!(color, want.evaluate([x, y], 2, mode));
            }
        }
    }
}

#[test]
fn a_box_over_whole_rows_gives_the_bytes_of_single_cells() {
    let mut random = Random(0xB0C5);
    for (lattice, mode, is_straight) in lattices() {
        let lattice = if is_straight {
            lattice.straight()
        } else {
            lattice
        };
        for _ in 0..3 {
            let axes = random_axes(&mut random, lattice);
            let size = axes.each_ref().map(|axis| axis.cells as usize);
            let edges = axes.each_ref().map(|axis| {
                let tile = axis.parts[0].tile() as f64 * TILE_TEXELS as f64;
                let low = tile + random.unit() * 500.0;
                [
                    low,
                    low + random.pick(&[0.4, 3.0, 60.0, 800.0]) * (0.5 + random.unit()),
                ]
            });
            let places = [0, 1].map(|axis: usize| axes[axis].places(edges[axis]));
            let cells = PictureCells::from_raw(size, random.picture(size));
            let around = PictureCells::from_raw(size, random.picture(size));
            let beyond = random.pick(&[None, Some(&around)]);
            for pass in 0..PASS_COUNT {
                let cells = cells.clone();
                let want = (cells.clone()).boxed_by_cells(lattice, beyond, &places, pass, mode);
                let boxed = || cells.boxed(lattice, beyond, &places, steps_of(&axes), pass, mode);
                let mut found = None;
                let threads = most_threads_of(|| found = Some(on_workers(3, boxed)));
                assert!(threads > 0);
                let found = found.unwrap();
                assert!(
                    is_same_where_read(&found, want.cells(), steps_of(&axes)),
                    "{lattice:?} {mode:?} {edges:?} {pass}"
                );
            }
        }
    }
}

#[test]
fn a_canvas_over_whole_rows_gives_the_bytes_of_single_cells() {
    let mut random = Random(0xCA2A5);
    for (lattice, mode, is_opaque) in lattices() {
        for is_straight in [false, true] {
            let lattice = if is_straight {
                lattice.straight()
            } else {
                lattice
            };
            let axes = [0, 1].map(|axis| {
                let start = random.pick(&[-300, 0, 450]);
                let end = start + random.pick(&[2, 40, 80]);
                let low = f64::from(start) + random.unit() * 9.0 - 4.5;
                let high = f64::from(end) + random.unit() * 9.0 - 4.5;
                CanvasAxis::new(lattice, axis, start..end, [low, high], start - 2..end + 1)
            });
            let axes = axes.each_ref();
            let canvas = random.picture([128, 128]);
            let texel = |x: i32, y: i32| {
                let [x, y] = [x, y].map(|at| at.rem_euclid(128) as usize);
                canvas[y * 128 + x]
            };
            let passes = (0..PASS_COUNT, mode);
            let want = CanvasByCells::cells_of(lattice, axes, is_opaque, passes.clone(), texel);
            let blurred = || BlurredCanvas::new(lattice, axes, is_opaque, passes, texel);
            let mut found = None;
            let threads = most_threads_of(|| found = Some(on_workers(3, blurred)));
            assert!(threads > 0);
            let found = found.unwrap();
            let steps = axes.map(|axis| axis.steps.as_slice());
            for pass in 0..PASS_COUNT {
                let want: Vec<_> = want.iter().map(|cells| cells[pass]).collect();
                assert!(
                    is_same_where_read(found.table(pass), &want, steps),
                    "{lattice:?} {mode:?} {is_opaque} {pass}"
                );
            }
        }
    }
}

/// Looks at the cells of a disc of this radius in a picture with 256 x 256 cells, and at how many of all of them a tent looks.
fn looks_at_disc(radius: f64) -> (usize, usize) {
    const SIDE: usize = 256;
    let lattice = Lattice::new(36.0);
    let cells = (0..SIDE * SIDE).map(|at| {
        let away = [at % SIDE, at / SIDE].map(|at| at as f64 - 127.5);
        if away[0].hypot(away[1]) < radius {
            [200, 60, 90, 255]
        } else {
            [0; 4]
        }
    });
    let cells = PictureCells::from_raw([SIDE; 2], cells.collect());
    let tent = lattice.tent();
    let all = 2 * SIDE * SIDE * (2 * tent.taps.len() + 1);
    LOOKS.set(0);
    let tent = RowTent::new(&tent, Export);
    let whole = [SIDE; 2].map(all_cells);
    on_workers(1, || {
        cells.blurred_by(
            &tent,
            whole,
            false,
            [Weights::Same(1.0); 2],
            BlurOptions::SINGLE,
        )
    });
    (LOOKS.get(), all)
}

#[test]
fn a_blur_looks_only_at_what_is_not_flat() {
    let (empty, all) = looks_at_disc(0.0);
    assert_eq!(empty, 0);
    let (small, _) = looks_at_disc(20.0);
    assert!(small < all / 5, "{small} of {all}");
    let (large, _) = looks_at_disc(110.0);
    assert!(large < all / 2, "{large} of {all}");
}
