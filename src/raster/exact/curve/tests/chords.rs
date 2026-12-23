//! Cubics against 4,096 chords whose ends are exact.

use super::*;

const CHORDS: i128 = 4_096;
/// Coordinates count in `1 / SCALE`.
const SCALE: i128 = CHORDS * CHORDS * CHORDS;

fn polyline(points: [GridPoint; 4]) -> Vec<[i128; 2]> {
    (0..=CHORDS)
        .map(|t| {
            let rest = CHORDS - t;
            let weights = [rest.pow(3), 3 * rest * rest * t, 3 * rest * t * t, t.pow(3)];
            [0, 1].map(|axis: usize| {
                let terms = points.iter().zip(weights);
                terms.map(|(p, weight)| i128::from(p[axis]) * weight).sum()
            })
        })
        .collect()
}

/// `(x * height, height, winding)` where the closed polyline crosses a line of samples.
fn crossings(line: &[[i128; 2]], y: i128) -> Vec<(i128, i128, i32)> {
    let closing = [line[line.len() - 1], line[0]];
    let edges = line.array_windows().chain([&closing]);
    edges
        .filter_map(|[a, b]| {
            let (low, high, winding) = if a[1] < b[1] { (a, b, 1) } else { (b, a, -1) };
            let height = high[1] - low[1];
            let x = low[0] * height + (y - low[1]) * (high[0] - low[0]);
            (low[1] <= y && y < high[1]).then_some((x, height, winding))
        })
        .collect()
}

/// Compares one cubic; returns its samples and those that a chord decides differently.
fn compare(points: [GridPoint; 4]) -> [usize; 2] {
    let line = polyline(points);
    let segment = Segment::Cubic(points);
    let area = window_around(&points);
    let grid = Grid::of(&segment, &area);
    let mut totals = [0; 2];
    for row in area.rows.clone() {
        for pass in 0..PASS_COUNT {
            let y = i128::from(sample_point(0, row, pass)[1]) * SCALE;
            let crossings = crossings(&line, y);
            for column in area.columns.clone() {
                let point = sample_point(column, row, pass);
                let x = i128::from(point[0]) * SCALE;
                let covered = crossings.iter().filter(|(at, height, _)| x * height >= *at);
                let by_chords: i32 = covered.map(|(_, _, winding)| winding).sum();
                let winding = grid.at([column, row], pass);
                totals[0] += 1;
                if winding != by_chords {
                    totals[1] += 1;
                    let distance = distance(&line, point);
                    assert!(distance < 0.01, "{points:?} {point:?}: {distance} units");
                    assert_eq!(winding, loop_winding(&segment, point).unwrap());
                }
            }
        }
    }
    totals
}

/// From a point to the nearest chord in units.
fn distance(line: &[[i128; 2]], point: [i64; 2]) -> f64 {
    let offset = |p: &[i128; 2]| {
        [0, 1].map(|axis: usize| (p[axis] - i128::from(point[axis]) * SCALE) as f64 / SCALE as f64)
    };
    let to_edge = |[a, b]: &[[i128; 2]; 2]| {
        let ([ax, ay], [bx, by]) = (offset(a), offset(b));
        let (dx, dy) = (bx - ax, by - ay);
        let length = (dx * dx + dy * dy).max(f64::MIN_POSITIVE);
        let t = (-(ax * dx + ay * dy) / length).clamp(0.0, 1.0);
        (ax + t * dx).hypot(ay + t * dy)
    };
    line.array_windows()
        .map(to_edge)
        .fold(f64::INFINITY, f64::min)
}

#[test]
fn cubics_match_4096_exact_chords() {
    let mut random = Random(71);
    let mut totals = [0; 2];
    for index in 0..240 {
        let cubic = random_cubic(&mut random, [300, 900, 2_600][index % 3]);
        let [samples, different] = compare(cubic);
        totals = [totals[0] + samples, totals[1] + different];
    }
    let [samples, different] = totals;
    assert!(samples > 30_000 && different < samples / 100, "{totals:?}");
}

#[test]
#[ignore = "the long form of the test above, run by hand in a release build"]
fn many_cubics_match_4096_exact_chords() {
    let mut random = Random(72);
    let mut totals = [0; 2];
    for index in 0..8_000 {
        let cubic = random_cubic(&mut random, [300, 900, 2_600][index % 3]);
        let [samples, different] = compare(cubic);
        totals = [totals[0] + samples, totals[1] + different];
    }
    assert!(
        totals[0] > 1_000_000 && totals[1] < totals[0] / 100,
        "{totals:?}"
    );
    println!("samples, decided differently by a chord: {totals:?}");
}
