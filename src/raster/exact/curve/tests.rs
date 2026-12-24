use std::hint::black_box;
use std::time::Instant;

use super::reference::{line_winding, loop_winding, outline_winding, sample_point};
use super::*;
use crate::raster::exact::PASS_COUNT;

mod arcs;
mod chords;
mod outline;
mod warped;

use outline::{assert_fan_and_rows, print_time};

const MAX_COORDINATE_UNITS: i32 = MAX_COORDINATE_TEXELS * UNITS_PER_TEXEL;

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32
    }

    fn within(&mut self, low: i32, high: i32) -> i32 {
        low + (self.next() % (high - low + 1) as u64) as i32
    }

    fn one_in(&mut self, count: u64) -> bool {
        self.next().is_multiple_of(count)
    }

    fn points<const N: usize>(&mut self, size: i32) -> [GridPoint; N] {
        std::array::from_fn(|_| [self.within(0, size), self.within(0, size)])
    }
}

fn window(columns: Range<i32>, rows: Range<i32>) -> TexelWindow {
    TexelWindow::new(columns, rows).unwrap()
}

/// The texels that the points touch, one more on every side.
fn window_around(points: &[GridPoint]) -> TexelWindow {
    let [columns, rows] = [0, 1].map(|axis: usize| {
        let values = points.iter().map(|point| point[axis].div_euclid(256));
        values.clone().min().unwrap() - 1..values.max().unwrap() + 2
    });
    window(columns, rows)
}

fn rows_of(segment: &Segment, window: &TexelWindow) -> Vec<CurveRow> {
    let area = CurveArea::new(segment).unwrap();
    let mut rows = Vec::new();
    area.append_rows(window, &mut rows);
    let bound = area.max_rows(window);
    assert!(rows.len() <= bound, "{segment:?}: {} > {bound}", rows.len());
    for same_row in rows.chunk_by(|a, b| a.row == b.row) {
        let row = window.rows.start + i32::from(same_row[0].row);
        let bound = area.max_rows(&TexelWindow {
            rows: row..row + 1,
            ..window.clone()
        });
        assert!(
            same_row.len() <= bound,
            "{segment:?} at {row}: {same_row:?}"
        );
    }
    rows
}

/// The winding that rows give every sample of a window.
struct Grid {
    window: TexelWindow,
    windings: Vec<[i32; PASS_COUNT]>,
}

impl Grid {
    fn new(window: &TexelWindow) -> Self {
        Self {
            window: window.clone(),
            windings: vec![[0; PASS_COUNT]; window.columns.len() * window.rows.len()],
        }
    }

    fn add(&mut self, rows: &[CurveRow]) {
        for row in rows {
            assert!(row.winding.abs() == 1 && row.start != row.end);
            let first = usize::from(row.row) * self.window.columns.len();
            for pass in 0..PASS_COUNT {
                let (start, end) = (row.start[pass], row.end[pass]);
                assert!(start < end || (start, end) == (0, 0));
                for column in start..end {
                    self.windings[first + usize::from(column)][pass] += i32::from(row.winding);
                }
            }
        }
    }

    fn of(segment: &Segment, window: &TexelWindow) -> Self {
        let mut grid = Self::new(window);
        grid.add(&rows_of(segment, window));
        grid
    }

    fn samples(&self) -> impl Iterator<Item = ([i32; 2], usize, i32)> {
        let width = self.window.columns.len();
        self.windings
            .iter()
            .enumerate()
            .flat_map(move |(index, windings)| {
                let texel = [
                    self.window.columns.start + (index % width) as i32,
                    self.window.rows.start + (index / width) as i32,
                ];
                windings
                    .iter()
                    .enumerate()
                    .map(move |(pass, winding)| (texel, pass, *winding))
            })
    }

    fn at(&self, [column, row]: [i32; 2], pass: usize) -> i32 {
        let row = (row - self.window.rows.start) as usize;
        let column = (column - self.window.columns.start) as usize;
        self.windings[row * self.window.columns.len() + column][pass]
    }
}

fn assert_matches_reference(segment: &Segment) -> usize {
    assert_matches_reference_in(segment, &window_around(segment.points()))
}

fn assert_matches_reference_in(segment: &Segment, window: &TexelWindow) -> usize {
    let grid = Grid::of(segment, window);
    for ([column, row], pass, winding) in grid.samples() {
        let expected = loop_winding(segment, sample_point(column, row, pass)).unwrap();
        assert_eq!(
            winding, expected,
            "{segment:?} at {column}, {row}, pass {pass}"
        );
    }
    grid.windings.len() * PASS_COUNT
}

/// Lane D's integer rule: inside the curve's triangle by the top-left rule, and `u^2 < v`.
fn triangle_rule([p0, p1, p2]: [GridPoint; 3], point: [i64; 2]) -> i32 {
    let winding: i32 = [[p0, p1], [p1, p2], [p2, p0]]
        .into_iter()
        .map(|edge| line_winding(edge, point))
        .sum();
    let [p0, p1, p2] = [p0, p1, p2].map(|p| p.map(i128::from));
    let cross = |a: [i128; 2], b: [i128; 2], c: [i128; 2]| {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    let sample = point.map(i128::from);
    let area = cross(p0, p1, p2);
    let [area, l1, l2] =
        [area, cross(p0, sample, p2), cross(p0, p1, sample)].map(|v| v * area.signum());
    if (l1 + 2 * l2).pow(2) < 4 * l2 * area {
        winding
    } else {
        0
    }
}

/// Compares random quadratics with lane D's rule; returns all samples and those the loop covers.
fn compare_quadratics(count: usize, seed: u64) -> [usize; 2] {
    let mut random = Random(seed);
    let mut totals = [0; 2];
    for _ in 0..count {
        let size = [300, 900, 2600][random.next() as usize % 3];
        let mut points: [GridPoint; 3] = random.points(size);
        if random.one_in(3) {
            points = points.map(|p| p.map(|v| v / 16 * 16));
        }
        if random.one_in(5) {
            points[1][1] = points[0][1];
        }
        let grid = Grid::of(&Segment::Quad(points), &window_around(&points));
        for ([column, row], pass, winding) in grid.samples() {
            let expected = triangle_rule(points, sample_point(column, row, pass));
            assert_eq!(
                winding, expected,
                "{points:?} at {column}, {row}, pass {pass}"
            );
            totals[0] += 1;
            totals[1] += usize::from(winding != 0);
        }
    }
    totals
}

#[test]
fn quadratics_match_the_integer_triangle_rule() {
    let [samples, covered] = compare_quadratics(2_000, 5);
    assert!(samples > 200_000 && covered > 10_000, "{samples} {covered}");
}

#[test]
#[ignore = "the long form of the test above, run by hand in a release build"]
fn many_quadratics_match_the_integer_triangle_rule() {
    let [samples, covered] = compare_quadratics(200_000, 77);
    assert!(
        samples > 1_000_000 && covered > 100_000,
        "{samples} {covered}"
    );
}

/// Every kind of cubic, half of them with many samples exactly on them.
fn random_cubic(random: &mut Random, size: i32) -> [GridPoint; 4] {
    let mut points: [GridPoint; 4] = random.points(size);
    let [p0, p1, p2, p3] = points;
    match random.next() % 8 {
        // A symmetric S, whose middle is a sample if the ends allow it.
        0 => points[2] = [p0[0] + p3[0] - p1[0], p0[1] + p3[1] - p1[1]],
        // A loop: the control points lie beyond the opposite ends.
        1 => {
            points[1] = [2 * p3[0] - p0[0], p1[1]];
            points[2] = [2 * p0[0] - p3[0], p2[1]];
        }
        // A cusp in the middle: both control points lie across the diagonal of a symmetric arch.
        2 => {
            let (half, height) = (p3[0] / 2, p1[1]);
            points = [[0, 0], [2 * half, height], [0, height], [2 * half, 0]];
        }
        3 => points[1] = p0,
        4 => points[2] = p1,
        5 => points[1][1] = p0[1],
        _ => {}
    }
    if random.one_in(2) {
        points = points.map(|p| p.map(|v| v / 32 * 32));
    }
    points
}

#[test]
fn cubics_match_the_reference() {
    let mut random = Random(11);
    for size in [200, 700, 2600] {
        let samples: usize = (0..400)
            .map(|_| assert_matches_reference(&Segment::Cubic(random_cubic(&mut random, size))))
            .sum();
        assert!(samples > 5_000);
    }
}

#[test]
#[ignore = "the long form of the test above, run by hand in a release build"]
fn many_cubics_match_the_reference() {
    let mut random = Random(911);
    let sizes = [100, 200, 400, 700, 2600];
    let samples: usize = (0..200_000)
        .map(|index| {
            let cubic = random_cubic(&mut random, sizes[index % sizes.len()]);
            assert_matches_reference(&Segment::Cubic(cubic))
        })
        .sum();
    assert!(samples > 1_000_000);
    println!("samples: {samples}");
}

/// Curves on a lattice so coarse that ends, turns, crossings and samples coincide all the time.
#[test]
fn coarse_curves_match_the_reference() {
    let mut random = Random(23);
    let mut most = 0;
    for _ in 0..6_000 {
        let mut lattice = |_| [32, 32].map(|half| half + 64 * random.within(0, 9));
        let cubic: [GridPoint; 4] = std::array::from_fn(&mut lattice);
        let quad: [GridPoint; 3] = std::array::from_fn(lattice);
        assert_matches_reference(&Segment::Quad(quad));
        assert_matches_reference(&Segment::Cubic(cubic));
        let rows = rows_of(&Segment::Cubic(cubic), &window_around(&cubic));
        let per_row = rows.chunk_by(|a, b| a.row == b.row).map(<[CurveRow]>::len);
        most = most.max(per_row.max().unwrap_or(0));
    }
    assert!((2..=MAX_ROWS_PER_TEXEL_ROW).contains(&most), "{most}");
}

/// Moves a curve so that its point at `numerator / denominator` is a sample.
fn cubic_through_sample(
    random: &mut Random,
    [numerator, denominator]: [i32; 2],
    pass: usize,
) -> ([GridPoint; 4], [i32; 2]) {
    let scale = denominator.pow(3);
    let limit = 1_200 / scale;
    let mut points: [GridPoint; 4] =
        std::array::from_fn(|_| [0, 1].map(|_| scale * random.within(-limit, limit)));
    let (t, rest) = (numerator, denominator - numerator);
    let weights = [rest.pow(3), 3 * rest * rest * t, 3 * rest * t * t, t.pow(3)];
    let texel = [random.within(-5, 5), random.within(-5, 5)];
    let sample = sample_point(texel[0], texel[1], pass);
    for axis in 0..2 {
        let sum: i32 = points
            .iter()
            .zip(weights)
            .map(|(p, weight)| p[axis] * weight)
            .sum();
        let shift = sample[axis] as i32 - sum / scale;
        points.iter_mut().for_each(|p| p[axis] += shift);
    }
    (points, texel)
}

#[test]
fn a_sample_on_the_curve_is_outside_the_loop() {
    let mut random = Random(31);
    for (index, t) in [
        [1, 2],
        [1, 3],
        [2, 3],
        [1, 4],
        [3, 4],
        [2, 5],
        [3, 7],
        [0, 1],
        [1, 1],
    ]
    .into_iter()
    .cycle()
    .take(3_600)
    .enumerate()
    {
        let pass = index % PASS_COUNT;
        let (points, texel) = cubic_through_sample(&mut random, t, pass);
        let segment = Segment::Cubic(points);
        let [left, right] = [-1, 1].map(|side| {
            let [x, y] = sample_point(texel[0], texel[1], pass);
            loop_winding(&segment, [x + side, y]).unwrap()
        });
        let window = window_around(&[points.as_slice(), &[texel.map(|v| v * 256)]].concat());
        let winding = Grid::of(&segment, &window).at(texel, pass);
        // Where the loop winds on one side only, the sample belongs to the other side.
        if left == 0 || right == 0 {
            assert_eq!(winding, 0, "{points:?} at {t:?}");
        }
        assert_matches_reference(&segment);
    }
}

/// The curve's top or bottom touches a sample on its chord: the hardest tie, because no piece needs to cross there.
#[test]
fn a_turn_on_the_chord_is_on_the_curve() {
    let mut random = Random(37);
    let mut on_one_side = 0;
    let mut within = |low: i64, high: i64| i64::from(random.within(low as i32, high as i32));
    // Elevenths are among the turns whose height f64 rounds.
    let turns = [
        [1, 1],
        [1, 2],
        [2, 1],
        [3, 1],
        [2, 3],
        [6, 5],
        [3, 8],
        [8, 3],
    ];
    for (index, [n, s]) in turns.into_iter().cycle().take(6_400).enumerate() {
        // The parameter is n / (n + s); the ends lie opposite each other around the sample.
        let unit = 3 * s * s * n * n * (n + s);
        let scale = [1, within(100, 1_500)][index / turns.len() % 2];
        let [i, j] = [0; 2].map(|_| within(1, 3));
        let [a, b] = [0; 2].map(|_| unit * within(1, 1 + 300 / unit) * (2 * within(0, 1) - 1));
        let (p0, p3) = ([i * a, i * b], [-j * a, -j * b]);
        let sum = |axis: usize| s.pow(3) * p0[axis] + n.pow(3) * p3[axis];
        let slope = s * s * p0[1] - n * n * p3[1];
        let y1 = -(slope * 3 * s * n * n + sum(1) * (2 * s * n - n * n)) / unit;
        let y2 = ((s * s - 2 * s * n) * sum(1) + 3 * s * s * n * slope) / unit;
        let x1 = unit * within(-600 / unit - 1, 600 / unit + 1);
        let x2 = -(sum(0) + 3 * s * s * n * x1) / (3 * s * n * n);
        let [x, y] = sample_point(1, -2, index % PASS_COUNT);
        let points = [p0, [x1, y1], [x2, y2], p3]
            .map(|p| [(p[0] * scale + x) as i32, (p[1] * scale + y) as i32]);
        let segment = Segment::Cubic(points);
        let sides = [x - 1, x + 1].map(|x| loop_winding(&segment, [x, y]).unwrap());
        on_one_side += usize::from(sides.contains(&0) && sides != [0; 2]);
        assert_matches_reference_in(&segment, &window(-3..6, -6..3));
    }
    assert!(on_one_side > 1_200, "{on_one_side}");
}

#[test]
fn chords_follow_the_top_left_rule_and_curves_exclude_their_samples() {
    // Samples of pass 0 are at x = 96 and y = 32 in each texel.
    let left_edge = Segment::Quad([[96, 32], [1_400, 288], [96, 544]]);
    let right_edge = Segment::Quad([[608, 32], [-800, 288], [608, 544]]);
    let window = window(-3..6, 0..3);
    let grid = Grid::of(&left_edge, &window);
    // The ends are on the curve, the chord between them is covered.
    assert_eq!([0, 1, 2].map(|row| grid.at([0, row], 0)), [0, -1, 0]);
    let grid = Grid::of(&right_edge, &window);
    assert_eq!([1, 2].map(|column| grid.at([column, 1], 0)), [1, 0]);

    // The point at 1/2 is a sample at x = 608: covered left of it, not at it.
    let middle = Segment::Quad([[96, 32], [1_120, 288], [96, 544]]);
    let grid = Grid::of(&middle, &window);
    assert_eq!([1, 2, 3].map(|column| grid.at([column, 1], 0)), [-1, 0, 0]);

    // A horizontal chord covers its samples from below only.
    let hangs = Segment::Quad([[96, 32], [352, 1_056], [608, 32]]);
    let stands = Segment::Quad([[96, 544], [352, -480], [608, 544]]);
    assert_eq!(
        [0, 1, 2].map(|column| Grid::of(&hangs, &window).at([column, 0], 0)),
        [0, 1, 0]
    );
    assert_eq!(
        [0, 1, 2].map(|column| Grid::of(&stands, &window).at([column, 2], 0)),
        [0; 3]
    );
    // The turn of `hangs` is the sample (352, 544): on the curve.
    assert_eq!(Grid::of(&hangs, &window).at([1, 2], 0), 0);
}

#[test]
fn degenerate_curves_have_no_rows() {
    let window = window(-10..10, -10..10);
    let curves = [
        Segment::Line([[0, 0], [900, 700]]),
        Segment::Quad([[96, 32]; 3]),
        Segment::Cubic([[96, 32]; 4]),
        // The control points are on the chord, some beyond its ends.
        Segment::Quad([[0, 0], [300, 300], [900, 900]]),
        Segment::Quad([[96, 32], [352, 288], [608, 544]]),
        Segment::Quad([[96, 32], [1_632, 1_568], [608, 544]]),
        Segment::Cubic([[0, 0], [256, 512], [512, 1_024], [768, 1_536]]),
        Segment::Cubic([[96, 32], [2_144, 2_080], [-1_440, -1_504], [608, 544]]),
        Segment::Cubic([[0, 0], [70, 210], [-30, -90], [10, 30]]),
        // Horizontal and vertical.
        Segment::Quad([[96, 32], [2_000, 32], [608, 32]]),
        Segment::Cubic([[96, 32], [2_000, 32], [-900, 32], [608, 32]]),
        Segment::Cubic([[96, 32], [96, 900], [96, -900], [96, 544]]),
    ];
    for curve in &curves {
        assert_eq!(rows_of(curve, &window), [], "{curve:?}");
        assert_matches_reference(curve);
    }
}

#[test]
fn a_window_cuts_the_rows_and_moves_their_origin() {
    let mut random = Random(41);
    for _ in 0..300 {
        let segment = Segment::Cubic(random_cubic(&mut random, 2_600));
        let whole = Grid::of(&segment, &window(-8..20, -8..20));
        let part = window(random.within(-6, 4)..7, random.within(-6, 4)..7);
        for (texel, pass, winding) in Grid::of(&segment, &part).samples() {
            assert_eq!(winding, whole.at(texel, pass), "{segment:?} {part:?}");
        }
        for empty in [
            window(3..3, 0..5),
            window(0..5, 3..3),
            window(400..500, 0..9),
        ] {
            assert_eq!(CurveArea::new(&segment).unwrap().max_rows(&empty), 0);
            assert_eq!(rows_of(&segment, &empty), []);
        }
    }
}

#[test]
fn points_snap_to_the_grid_with_ties_to_even() {
    let snapped = |units: f64| snap_point([units / 256.0, 0.0]).unwrap()[0];
    // f32 clip coordinates have steps of 1/256 unit, at the end of a tile after a first rounding to 1/128.
    let (noise, offset) = (0.0015, 0.012);
    for (units, expected) in [(0.0, 0), (0.5, 0), (1.0, 1), (-0.5, 0), (25_601.5, 25_602)] {
        assert_eq!(snapped(units), expected, "{units}");
    }
    for (tie, even, below, above) in [(1.5, 2, 1, 2), (2.5, 2, 2, 3), (-1.5, -2, -2, -1)] {
        assert_eq!(
            [tie - noise, tie, tie + noise].map(snapped),
            [even; 3],
            "{tie}"
        );
        assert_eq!(
            [tie - offset, tie + offset].map(snapped),
            [below, above],
            "{tie}"
        );
    }
}

#[test]
fn coordinates_out_of_range_are_errors() {
    let max = f64::from(MAX_COORDINATE_TEXELS);
    assert_eq!(
        snap_point([max, -max]).unwrap(),
        [MAX_COORDINATE_UNITS, -MAX_COORDINATE_UNITS]
    );
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            snap_point([0.0, bad]),
            Err(DesignError::InvalidParams(_))
        ));
    }
    for bad in [max + 0.001, -max - 0.001, 1e300, f64::MIN] {
        let error = snap_point([bad, 0.0]).unwrap_err();
        assert!(matches!(
            error,
            DesignError::LimitExceeded {
                limit: COORDINATE_LIMIT,
                ..
            }
        ));
    }
    for bad in [MAX_COORDINATE_UNITS + 1, i32::MAX, i32::MIN] {
        let quad = Segment::Quad([[0, 0], [bad, 0], [5, 5]]);
        assert!(CurveArea::new(&quad).is_err());
        assert!(loop_winding(&quad, [0, 0]).is_err());
    }
    assert!(TexelWindow::new(0..65_536, 0..1).is_err());
    assert!(TexelWindow::new(i32::MIN..i32::MAX, 0..1).is_err());
    assert!(TexelWindow::new(Range { start: 1, end: 0 }, 0..1).is_err());
}

#[test]
fn the_largest_curves_match_the_reference() {
    let mut random = Random(53);
    for size in [1 << 22, 1 << 24, MAX_COORDINATE_UNITS] {
        for index in 0..300 {
            let mut point = |_| [0, 1].map(|_| random.within(-size, size));
            let cubic: [GridPoint; 4] = std::array::from_fn(&mut point);
            let quad: [GridPoint; 3] = std::array::from_fn(&mut point);
            for segment in [Segment::Cubic(cubic), Segment::Quad(quad)] {
                let end = segment.points()[index % segment.points().len()].map(|v| v / 256);
                let edge = MAX_COORDINATE_TEXELS;
                let [columns, rows] = end.map(|v| (v - 40).max(-edge)..(v + 40).min(edge));
                let whole = window(-20_000..20_000, -20_000..20_000);
                assert!(CurveArea::new(&segment).unwrap().max_rows(&whole) <= 160_000);
                let grid = Grid::of(&segment, &window(columns, rows));
                for ([column, row], pass, winding) in grid.samples().step_by(37) {
                    let point = sample_point(column, row, pass);
                    assert_eq!(
                        winding,
                        loop_winding(&segment, point).unwrap(),
                        "{segment:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn chord_crossings_match_the_reference() {
    let mut random = Random(61);
    for _ in 0..2_000 {
        let line: [GridPoint; 2] = random.points(900).map(|p| p.map(|v| v / 32 * 32 - 300));
        let area = CurveArea::new(&Segment::Line(line)).unwrap();
        for (row, pass) in (-3..4).flat_map(|row| (0..PASS_COUNT).map(move |pass| (row, pass))) {
            let crossing = area.chord_crossing(row, pass);
            for column in -3..4 {
                let winding = crossing.map_or(
                    0,
                    |(first, winding)| {
                        if column >= first { winding } else { 0 }
                    },
                );
                assert_eq!(winding, line_winding(line, sample_point(column, row, pass)));
            }
        }
    }
}
