//! Cubics whose control points do not lie on the grid.

use super::super::warped::double_points;
use super::*;

/// Points at a fraction of a unit, in texels.
fn random_points(random: &mut Random, size: i32) -> [[f64; 2]; 4] {
    let whole: [GridPoint; 4] = random_cubic(random, size);
    whole.map(|p| p.map(|v| (f64::from(v) + f64::from(random.within(-500, 500)) / 1000.0) / 256.0))
}

fn of_cubic(texels: [[f64; 2]; 4]) -> DesignResult<Segment> {
    Segment::of_cubic(texels, texels.map(|point| point.map(|v| v as f32)))
}

/// Whether the outline of a curve and its chord covers a sample, given in units.
fn covers(texels: [[f64; 2]; 4], [column, row]: [i32; 2], pass: usize) -> bool {
    let segment = of_cubic(texels).unwrap();
    Grid::of(&segment, &window_around(segment.points())).at([column, row], pass) != 0
}

#[test]
fn warped_cubics_match_the_reference() {
    let mut random = Random(23);
    let mut warped = 0;
    for size in [200, 700, 2600] {
        for _ in 0..400 {
            let segment = of_cubic(random_points(&mut random, size)).unwrap();
            warped += usize::from(matches!(segment, Segment::Warped(_)));
            assert_matches_reference(&segment);
        }
    }
    assert!(warped > 900, "{warped}");
}

#[test]
fn points_on_the_grid_leave_the_cubic_alone() {
    let mut random = Random(29);
    for _ in 0..200 {
        let points: [GridPoint; 4] = random.points(2600);
        let texels = points.map(|p| p.map(|v| f64::from(v) / 256.0));
        assert_eq!(of_cubic(texels).unwrap(), Segment::Cubic(points));
    }
}

#[test]
fn the_parts_agree_with_the_corners_and_meet_on_the_diagonal() {
    let mut random = Random(31);
    let mut joints = 0;
    for _ in 0..2_000 {
        let Segment::Warped(warped) = of_cubic(random_points(&mut random, 2600)).unwrap() else {
            continue;
        };
        let origin = warped.points[0].map(f64::from);
        let ends = [(0, 0, 0.0), (1, 3, 1.0)];
        for (part, point, t) in ends {
            let [at, ..] = part_of(&warped.parts[part], [t, t]);
            let grid =
                [0, 1].map(|axis: usize| f64::from(warped.points[point][axis]) - origin[axis]);
            let inner = warped.joint == 1.0;
            assert!(inner || (0..2).all(|axis| (at[axis] - grid[axis]).abs() < 1e-6));
        }
        if warped.joint < 1.0 {
            joints += 1;
            let [a, b] = warped
                .parts
                .map(|part| part_of(&part, [warped.joint; 2])[0]);
            let size = a[0].abs().max(a[1].abs()).max(1.0);
            assert!(
                (0..2).all(|axis| (a[axis] - b[axis]).abs() < 1e-6 * size),
                "{warped:?}"
            );
        }
    }
    assert!(joints > 500, "{joints}");
}

/// Read from the contour lines of an export; the cubic through the rounded points gets every one of them wrong.
#[test]
fn samples_of_an_export_lie_on_the_side_that_figma_shows() {
    type Case = ([[f64; 2]; 4], [i32; 2], usize, bool);
    #[rustfmt::skip]
    let cases: [Case; 7] = [
        // The diagonal from the first to the third point is the shorter one.
        ([[117.130981, 0.050842], [79.755554, 9.273804], [46.314331, 37.432465], [0.044037, 76.446442]], [55, 31], 1, false),
        ([[0.380314, 21.58844], [16.098511, 18.931396], [32.927231, 15.194946], [50.353928, 0.913361]], [15, 18], 1, true),
        // The other diagonal is.
        ([[0.122101, 0.24411], [38.783768, 25.048187], [64.016495, 60.622467], [86.169968, 92.035522]], [55, 51], 1, true),
        ([[0.596966, 11.436052], [17.87286, 1.961429], [59.421387, 0.435853], [67.713814, 7.019914]], [34, 3], 1, true),
        ([[79.988373, 0.713516], [51.326889, 19.843277], [24.200836, 44.777344], [0.230972, 66.850159]], [34, 35], 3, false),
        // One point lies inside the triangle of the others.
        ([[0.735817, 0.452877], [43.444, 46.462952], [83.230499, 78.423515], [115.197189, 104.139862]], [33, 33], 3, true),
        ([[0.202866, 0.378983], [27.430161, 23.951859], [45.495239, 39.501694], [42.037811, 54.63797]], [15, 13], 3, true),
    ];
    for (points, texel, pass, is_covered) in cases {
        assert_eq!(covers(points, texel, pass), is_covered, "{points:?}");
        let rounded = points.map(|point| snap_point(point).unwrap());
        let through_grid = Grid::of(&Segment::Cubic(rounded), &window_around(&rounded));
        assert_eq!(through_grid.at(texel, pass) != 0, !is_covered);
    }
}

/// Of the same export: the curve would meet itself just past its start, and Figma cuts it there.
#[test]
fn a_cubic_is_cut_where_it_meets_itself() {
    let whole = [
        [61.404266, 5.050545],
        [61.14798, 4.967514],
        [32.78688, 0.068596],
        [0.837936, 6.129967],
    ];
    let cuts: Vec<f64> = double_points(&whole).collect();
    assert!(
        cuts.len() == 1 && (cuts[0] - 0.097).abs() < 0.001,
        "{cuts:?}"
    );
    let rest = part_of(&whole, [cuts[0], 1.0]);
    assert!(!covers(whole, [44, 3], 1));
    assert!(covers(rest, [44, 3], 1));
    let arch = [[0.0, 0.0], [0.0, 10.0], [10.0, 10.0], [10.0, 0.0]];
    assert_eq!(double_points(&arch).count(), 0);
}

/// Counts of covered samples, read from the charts of two exports (dashstack 0:20093 and 0:29397).
#[test]
fn an_s_is_cut_where_it_crosses_its_chord() {
    type Case = ([[f32; 2]; 4], [f64; 2], &'static [([i32; 2], usize)]);
    #[rustfmt::skip]
    let cases: [Case; 2] = [
        (
            [[854.1929, 189.60945], [947.87524, 189.60945], [1006.319, 7.251144e-16], [1048.7788, 0.0]],
            [227.0, 312.0],
            &[([2516, 642], 16), ([2473, 694], 11), ([2447, 733], 11), ([2429, 761], 11), ([2410, 791], 15)],
        ),
        (
            [[746.7614, 189.60945], [828.6614, 189.60945], [879.7547, 7.251144e-16], [916.8744, 0.0]],
            [382.0, 305.8671875],
            &[([2338, 960], 16), ([2469, 787], 13), ([2477, 772], 3), ([2511, 712], 7)],
        ),
    ];
    for (own, moved, counts) in cases {
        let mut below: Vec<Segment> = drawn_parts(own.map(|p| p.map(f64::from)))
            .map(|part| {
                // Two texels per pixel of an export at 2x.
                let texels = part.map(|p| [0, 1].map(|axis: usize| (p[axis] + moved[axis]) * 4.0));
                Segment::of_cubic(texels, part.map(|p| p.map(|v| v as f32))).unwrap()
            })
            .collect();
        let [start, end] = [below[0].points()[0], below[below.len() - 1].points()[3]];
        let floor = 4_000 * UNITS_PER_TEXEL;
        let around = [end, [end[0], floor], [start[0], floor], start];
        below.extend(
            around
                .windows(2)
                .map(|side| Segment::Line([side[0], side[1]])),
        );
        for &([x, y], count) in counts {
            let covered = (0..4 * PASS_COUNT).filter(|index| {
                let (texel, pass) = ((index / PASS_COUNT) as i32, index % PASS_COUNT);
                let point = sample_point(2 * x + texel % 2, 2 * y + texel / 2, pass);
                outline_winding(&[&below], point).unwrap() != 0
            });
            assert_eq!(covered.count(), count, "{x}, {y}");
        }
    }

    // The contour lines of 0:12113 and their 2x RE1 copy stay whole; longer flat S-curves of D5-flat-S are cut.
    let flat = [
        [74.621124, 7.703252],
        [76.156624, 7.8658533],
        [77.79876, 8.028455],
        [79.5262, 8.211382],
    ];
    let flat_re1 = [
        [149.24225, 15.406504],
        [152.31325, 15.731707],
        [155.59752, 16.05691],
        [159.0524, 16.422764],
    ];
    let ds_30_004 = [
        [5.104242, 1.0],
        [14.4998, 4.42396],
        [23.899462, 7.836644],
        [33.29502, 11.260604],
    ];
    let ds_30_03 = [
        [5.104242, 1.0],
        [14.490908, 4.4483924],
        [23.908354, 7.812212],
        [33.29502, 11.260604],
    ];
    assert_eq!(drawn_parts(flat).count(), 1);
    assert_eq!(drawn_parts(flat_re1).count(), 1);
    assert_eq!(drawn_parts(ds_30_004).count(), 2);
    assert_eq!(drawn_parts(ds_30_03).count(), 2);
}

/// The outlined buttons of an export (material3) show the corners of 16 px at the lower left of nodes with these heights.
#[test]
fn a_quarter_circle_is_split_as_f32_has_its_diagonals() {
    let near = 16.0 * (1.0 - 0.552_284_749_8);
    for (height, from_second) in [
        (32.0, true),
        (40.0, true),
        (56.0, true),
        (96.0, true),
        (136.0, false),
    ] {
        let corner = [
            [16.0, height],
            [near, height],
            [0.0, height - near],
            [0.0, height - 16.0],
        ];
        let own = corner.map(|point| point.map(|v| v as f32));
        let texels = corner.map(|point| point.map(|v| 2.0 * v));
        let Segment::Warped(warped) = Segment::of_cubic(texels, own).unwrap() else {
            panic!("the handles are not on the grid")
        };
        // The point that the first triangle leaves out is the only one that is not on the grid.
        let left_out = if from_second { 2 } else { 3 };
        let on_grid = |index: usize| warped.parts[0][index].iter().all(|v| v.fract() == 0.0);
        assert_eq!(
            [0, 1, 2, 3].map(on_grid),
            [0, 1, 2, 3].map(|index| index != left_out),
            "{height}"
        );
    }
}
