//! Whole outlines: fan and rows together give the winding of the reference.

use super::*;

/// The letter g of Inter Regular in 1/2048 em; `false` marks the control point of a quadratic.
const LETTER: [&[(i16, i16, bool)]; 2] = [
    &[
        (611, -442, true),
        (487, -442, false),
        (306, -379, false),
        (186, -275, false),
        (151, -214, true),
        (297, -120, true),
        (321, -152, false),
        (392, -230, false),
        (513, -285, false),
        (611, -285, true),
        (745, -285, false),
        (918, -157, false),
        (918, -19, true),
        (918, 205, true),
        (901, 205, true),
        (882, 173, false),
        (813, 85, false),
        (684, 18, false),
        (576, 18, true),
        (442, 18, false),
        (228, 145, false),
        (104, 389, false),
        (104, 564, true),
        (104, 737, false),
        (226, 992, false),
        (441, 1132, false),
        (580, 1132, true),
        (688, 1132, false),
        (817, 1061, false),
        (887, 969, false),
        (906, 939, true),
        (923, 939, true),
        (923, 1118, true),
        (1098, 1118, true),
        (1098, -29, true),
        (1098, -173, false),
        (968, -356, false),
        (747, -442, false),
    ],
    &[
        (606, 178, true),
        (708, 178, false),
        (848, 271, false),
        (920, 446, false),
        (920, 568, true),
        (920, 687, false),
        (849, 868, false),
        (709, 971, false),
        (606, 971, true),
        (500, 971, false),
        (358, 862, false),
        (287, 680, false),
        (287, 568, true),
        (287, 453, false),
        (359, 277, false),
        (501, 178, false),
    ],
];

/// The letter with an em of `size` texels and its origin at `origin`; `cubic` raises the degree.
fn letter(size: f64, origin: [f64; 2], cubic: bool) -> Vec<Vec<Segment>> {
    let place = |[x, y]: [f64; 2]| {
        let scale = size / 2048.0;
        snap_point([origin[0] + x * scale, origin[1] - y * scale]).unwrap()
    };
    let contour = |points: &&[(i16, i16, bool)]| {
        let middle = |a: [f64; 2], b: [f64; 2]| [0, 1].map(|i| f64::midpoint(a[i], b[i]));
        let at = |index: usize| {
            let (x, y, is_end) = points[index % points.len()];
            ([f64::from(x), f64::from(y)], is_end)
        };
        let mut segments = Vec::new();
        let mut from = at(0).0;
        let mut index = 1;
        while index <= points.len() {
            let (point, is_end) = at(index);
            index += 1;
            if is_end {
                segments.push(Segment::Line([place(from), place(point)]));
                from = point;
                continue;
            }
            let (next, next_is_end) = at(index);
            let to = if next_is_end {
                index += 1;
                next
            } else {
                middle(point, next)
            };
            segments.push(if cubic {
                let third = |end: [f64; 2]| [0, 1].map(|i| (end[i] + 2.0 * point[i]) / 3.0);
                Segment::Cubic([from, third(from), third(to), to].map(place))
            } else {
                Segment::Quad([from, point, to].map(place))
            });
            from = to;
        }
        segments
    };
    LETTER.iter().map(contour).collect()
}

/// The winding of a triangle as a rasterizer with the top-left rule counts it.
fn triangle_winding(corners: [GridPoint; 3], point: [i64; 2]) -> i32 {
    let [a, b, c] = corners.map(|corner| corner.map(i64::from));
    let turn = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    if turn == 0 {
        return 0;
    }
    let is_inside = [[a, b], [b, c], [c, a]].into_iter().all(|[from, to]| {
        let [dx, dy] = [0, 1].map(|axis: usize| (to[axis] - from[axis]) * turn.signum());
        let side = dx * (point[1] - from[1]) - dy * (point[0] - from[0]);
        // Clockwise on the screen, a left edge goes up and a top edge goes right.
        side > 0 || (side == 0 && (dy < 0 || (dy == 0 && dx > 0)))
    });
    if is_inside { -turn.signum() as i32 } else { 0 }
}

/// Compares fan plus rows with the reference and returns the number of covered samples.
pub(super) fn assert_fan_and_rows(contours: &[impl AsRef<[Segment]>]) -> usize {
    let segments: Vec<Segment> = contours.iter().flat_map(|c| c.as_ref().to_vec()).collect();
    let points: Vec<GridPoint> = segments.iter().flat_map(|s| s.points().to_vec()).collect();
    let window = window_around(&points);
    let mut grid = Grid::new(&window);
    for segment in &segments {
        grid.add(&rows_of(segment, &window));
    }
    // Every contour gets the same anchor, as a path has in the stencil's worst case.
    let anchor = points[0];
    let mut covered = 0;
    for ([column, row], pass, rows) in grid.samples() {
        let point = sample_point(column, row, pass);
        let fan: i32 = segments
            .iter()
            .map(|segment| triangle_winding([anchor, segment.start(), segment.end()], point))
            .sum();
        let expected = outline_winding(contours, point).unwrap();
        assert_eq!(fan + rows, expected, "{column}, {row}, pass {pass}");
        covered += usize::from(expected != 0);
    }
    covered
}

#[test]
fn fan_and_rows_fill_a_letter() {
    for size in [22.0, 28.0, 32.0, 64.0, 65.5] {
        for origin in [[0.0, 0.0], [10.25, 30.0], [-3.4, 7.77]] {
            for cubic in [false, true] {
                let covered = assert_fan_and_rows(&letter(size, origin, cubic));
                // The letter covers 0.176 em^2.
                let expected = 4.0 * 0.176 * size * size;
                assert!(
                    (covered as f64 - expected).abs() < 0.05 * expected,
                    "{covered} {size}"
                );
            }
        }
    }
}

/// Text puts many ends and turns on sample lines when its em is a multiple of 2048 / 64.
#[test]
fn fan_and_rows_fill_a_letter_on_the_sample_grid() {
    for origin in [[0.375, 0.125], [0.125, 0.625], [0.0, 0.875]] {
        assert_fan_and_rows(&letter(8.0, origin, false));
        assert_fan_and_rows(&letter(128.0, origin, true));
    }
}

/// A circle of four cubics, both ways round, one inside the other.
#[test]
fn fan_and_rows_fill_rings() {
    let circle = |radius: f64, reverse: bool| -> Vec<Segment> {
        let k = 0.552_284_749_830_793_6;
        let place = |[x, y]: [f64; 2]| snap_point([9.3 + radius * x, 9.6 + radius * y]).unwrap();
        let mut arcs: Vec<Segment> = [[1.0, 0.0], [0.0, 1.0], [-1.0, 0.0], [0.0, -1.0]]
            .into_iter()
            .map(|[x, y]: [f64; 2]| {
                let arc = [
                    [x, y],
                    [x - k * y, y + k * x],
                    [k * x - y, k * y + x],
                    [-y, x],
                ];
                Segment::Cubic(arc.map(place))
            })
            .collect();
        if reverse {
            arcs.reverse();
            for arc in &mut arcs {
                if let Segment::Cubic(points) = arc {
                    points.reverse();
                }
            }
        }
        arcs
    };
    let ring = assert_fan_and_rows(&[circle(8.0, false), circle(5.0, true)]);
    let area = 4.0 * std::f64::consts::PI * (64.0 - 25.0);
    assert!((ring as f64 - area).abs() < 0.05 * area, "{ring} {area}");
    assert_fan_and_rows(&[circle(8.0, false), circle(5.0, false)]);
}

#[test]
#[ignore = "prints times, run by hand in a release build"]
fn time_per_row() {
    for cubic in [false, true] {
        for size in [28.0, 64.0, 400.0] {
            let origins = (0..64).map(|i| [f64::from(i) * 0.37, size + f64::from(i) * 0.61]);
            let curves: Vec<Segment> = origins
                .flat_map(|origin| letter(size, origin, cubic).into_iter().flatten())
                .filter(|segment| !matches!(segment, Segment::Line(_)))
                .collect();
            let kind = if cubic { "cubics" } else { "quadratics" };
            print_time(&format!("{kind}, em {size}"), &curves);
        }
    }
}

pub(super) fn print_time(name: &str, curves: &[Segment]) {
    const REPEATS: usize = 200;
    let canvas = window(0..4_096, 0..4_096);
    let (mut rows, mut count, mut bound) = (Vec::with_capacity(1 << 20), 0, 0);
    let start = Instant::now();
    for _ in 0..REPEATS {
        rows.clear();
        for curve in black_box(curves) {
            let area = CurveArea::new(curve).unwrap();
            bound += area.max_rows(&canvas);
            area.append_rows(&canvas, &mut rows);
        }
        count += black_box(&rows).len();
    }
    let time = start.elapsed().as_secs_f64() * 1e9;
    let drawn = (REPEATS * curves.len()) as f64;
    println!(
        "{name}: {:.1} rows per curve, bound {:.1}, {:.0} ns per curve, {:.0} ns per row",
        count as f64 / drawn,
        bound as f64 / drawn,
        time / drawn,
        time / count as f64,
    );
}
