//! Rounded rectangles against the measured rule, sample by sample.

use super::*;

fn area(edges: [f64; 4], radii: [f64; 4]) -> RoundedRect {
    RoundedRect {
        edges,
        radii,
        radii_down: radii,
        is_smoothed: false,
        used_as: RectUse::Area,
    }
}

fn is_circular(outline: &[Segment; 8]) -> bool {
    outline
        .iter()
        .any(|segment| matches!(segment, Segment::Arc(_)))
}

/// Lane D's rule: inside the rounded edges by the top-left rule, and in a corner no farther from its centre than the radius.
fn is_inside(edges: [f64; 4], radius: f64, point: [i64; 2]) -> bool {
    const SCALE: f64 = (1_u64 << 30) as f64;
    let shorter = (edges[2] - edges[0]).min(edges[3] - edges[1]);
    let radius = (radius.min(shorter / 2.0) * 256.0 * SCALE).round() as i128;
    let [left, top, right, bottom] =
        edges.map(|edge| i128::from(snap_point([edge, 0.0]).unwrap()[0]));
    let [x, y] = point.map(i128::from);
    let scale = |units: i128| units << 30;
    let in_box = (left..right).contains(&x) && (top..bottom).contains(&y);
    in_box
        && [scale(x - left), scale(right - x)]
            .into_iter()
            .all(|from_side| {
                [scale(y - top), scale(bottom - y)]
                    .into_iter()
                    .all(|from_level| {
                        let (dx, dy) = (radius - from_side, radius - from_level);
                        dx <= 0 || dy <= 0 || dx * dx + dy * dy <= radius * radius
                    })
            })
}

/// Compares fan plus rows and the reference with the rule; returns samples exactly on a circle.
fn assert_rule(edges: [f64; 4], radius: f64) -> usize {
    let outline = area(edges, [radius; 4]).outline().unwrap();
    assert!(is_circular(&outline));
    assert_fan_and_rows(std::slice::from_ref(&outline));
    let points: Vec<GridPoint> = outline.iter().flat_map(|s| s.points().to_vec()).collect();
    let mut on_circle = 0;
    for (texel, pass, _) in Grid::new(&window_around(&points)).samples() {
        let point = sample_point(texel[0], texel[1], pass);
        let winding = outline_winding(std::slice::from_ref(&outline), point).unwrap();
        let expected = is_inside(edges, radius, point);
        assert_eq!(
            winding,
            -i32::from(expected),
            "{edges:?} {radius} {texel:?} {pass}"
        );
        // A radius a hair larger cuts off exactly the samples on the circle.
        on_circle += usize::from(expected && !is_inside(edges, radius + 1e-7, point));
    }
    on_circle
}

#[test]
fn circles_follow_the_measured_rule_off_the_grid() {
    let mut random = Random(83);
    for index in 0..400 {
        let mut between = |low: f64, high: f64| {
            low + (high - low) * f64::from(random.within(0, 1 << 24)) / f64::from(1 << 24)
        };
        let (left, top) = (between(-4.0, 4.0), between(-4.0, 4.0));
        let (width, height) = (between(0.0, 9.0), between(0.0, 9.0));
        // Every third is a pill or a circle, whose opposite corners meet.
        let radius = [between(0.0, 5.0), 9.0, between(0.0, 1.0)][index % 3];
        let height = if index % 6 == 1 { width } else { height };
        // Callers often have an f32 radius.
        let radius = f64::from(radius as f32);
        assert_rule([left, top, left + width, top + height], radius);
    }
}

#[test]
fn samples_on_a_circle_are_inside() {
    let mut random = Random(89);
    let mut on_circle = 0;
    for index in 0..60 {
        // The corner is a sample, so whole texels hold 3, 4, 5 and other right triangles.
        let [left, top] = sample_point(random.within(-3, 3), random.within(-3, 3), index % 4)
            .map(|v| v as f64 / 256.0);
        let radius = f64::from(random.within(1, 2) * 5);
        let width = 2.0 * radius + f64::from(random.within(0, 2));
        let height = 2.0 * radius + f64::from(random.within(0, 2));
        on_circle += assert_rule([left, top, left + width, top + height], radius);
    }
    assert!(on_circle > 200, "{on_circle}");
}

/// Rounding moves two sides together or apart by up to a unit, but the radius only follows the exact size.
#[test]
fn opposite_corners_that_meet_follow_the_rule() {
    let mut random = Random(101);
    for index in 0..1_200 {
        // The middles of the top and left sides are samples, or up to a unit beside them.
        let [x, y] = sample_point(0, 0, index % PASS_COUNT)
            .map(|v| (v + i64::from(random.within(-1, 1))) as f64);
        let half = [0, 256, 1_024, random.within(1, 700)][random.next() as usize % 4];
        let mut nudge = || f64::from(random.within(-45, 45)) / 100.0;
        let across = [
            x - f64::from(half) + nudge(),
            x + f64::from(half + index as i32 % 2) + nudge(),
        ];
        let height = [512.0, 2_048.0][index / 4 % 2];
        let along = [y + nudge(), y + height + nudge()];
        let edges = [across[0], along[0], across[1], along[1]];
        if across[0] > across[1] {
            continue;
        }
        let turned = [along[0], across[0], along[1], across[1]];
        for edges in [edges, turned] {
            assert_rule(edges.map(|edge| edge / 256.0), 4.0);
        }
    }
}

#[test]
fn at_tangent_points_the_sides_decide() {
    // Samples of pass 0 lie on all four sides; the corners' circles touch them at (7, 2) and so on.
    let edges = [2.375, 2.125, 22.375, 22.125];
    let outline = area(edges, [5.0; 4]).outline().unwrap();
    let square = area(edges, [0.0; 4]).outline().unwrap();
    for (texel, is_covered) in [
        ([7, 2], true),
        ([17, 2], true),
        ([2, 7], true),
        ([2, 17], true),
        ([22, 7], false),
        ([22, 17], false),
        ([7, 22], false),
        ([17, 22], false),
        // Beside the tangent points the circle has left the side.
        ([6, 2], false),
        ([2, 6], false),
        ([5, 3], true),
        ([4, 3], true),
        ([3, 3], false),
    ] {
        let point = sample_point(texel[0], texel[1], 0);
        let covers = |outline: &[Segment; 8]| {
            outline_winding(std::slice::from_ref(outline), point).unwrap() != 0
        };
        assert_eq!(covers(&outline), is_covered, "{texel:?}");
        assert!(!is_covered || covers(&square), "{texel:?}");
    }
}

#[test]
fn a_ring_of_circles_leaves_its_hole_open() {
    let circle = |radius: f64| {
        let edges = [8.0 - radius, 8.0 - radius, 8.0 + radius, 8.0 + radius];
        area(edges, [radius; 4]).outline().unwrap()
    };
    let covered = |radius: f64| assert_fan_and_rows(&[circle(radius)]);
    let mut winding_two = 0;
    for (texel, pass, _) in Grid::new(&window(-1..17, -1..17)).samples() {
        let point = sample_point(texel[0], texel[1], pass);
        let both = outline_winding(&[circle(7.8), circle(5.0)], point).unwrap();
        winding_two += usize::from(both == -2);
    }
    assert_eq!(winding_two, covered(5.0));
    let expected = 4.0 * std::f64::consts::PI * 7.8 * 7.8;
    assert!((covered(7.8) as f64 - expected).abs() < 0.02 * expected);
}

#[test]
fn only_plain_areas_with_equal_radii_are_circular() {
    let plain = area([0.3, 0.6, 90.3, 60.6], [20.0; 4]);
    assert!(is_circular(&plain.outline().unwrap()));
    let others = [
        RoundedRect {
            is_smoothed: true,
            ..plain
        },
        RoundedRect {
            used_as: RectUse::StrokeRing,
            ..plain
        },
        RoundedRect {
            radii: [20.0, 20.0, 20.0, 19.0],
            radii_down: [20.0, 20.0, 20.0, 19.0],
            ..plain
        },
        RoundedRect {
            radii: [20.0, 0.0, 0.0, 20.0],
            radii_down: [20.0, 0.0, 0.0, 20.0],
            ..plain
        },
    ];
    for rect in others {
        let outline = rect.outline().unwrap();
        assert!(!is_circular(&outline), "{rect:?}");
        assert_fan_and_rows(std::slice::from_ref(&outline));
    }
    let outline = others[1].outline().unwrap();
    let place = |x: f64, y: f64| snap_point([0.3 + x, 0.6 + y]).unwrap();
    let handle = 20.0 * (1.0 - 0.552_284_749_8);
    let corner = [
        place(0.0, 20.0),
        place(0.0, handle),
        place(handle, 0.0),
        place(20.0, 0.0),
    ];
    assert_eq!(outline[0], Segment::Cubic(corner));
    assert_eq!(
        outline[1],
        Segment::Line([place(20.0, 0.0), place(70.0, 0.0)])
    );
}

#[test]
fn a_mirrored_rect_keeps_its_radii_at_their_corners() {
    let radii = [1.0, 2.0, 3.0, 4.0];
    let straight = area([1.0, 2.0, 21.0, 32.0], radii).outline().unwrap();
    let mirrored = [
        area([21.0, 2.0, 1.0, 32.0], [2.0, 1.0, 4.0, 3.0]),
        area([1.0, 32.0, 21.0, 2.0], [4.0, 3.0, 2.0, 1.0]),
        area([21.0, 32.0, 1.0, 2.0], [3.0, 4.0, 1.0, 2.0]),
    ];
    for rect in mirrored {
        assert_eq!(rect.outline().unwrap(), straight);
    }
}

#[test]
fn rects_out_of_range_are_errors() {
    let edges = [0.0, 0.0, 10.0, 10.0];
    for bad in [f64::NAN, f64::INFINITY, -1.0, 1e300] {
        assert!(area(edges, [bad; 4]).outline().is_err(), "{bad}");
    }
    for bad in [f64::NAN, f64::NEG_INFINITY, 1e300, 3e6] {
        for radii in [[2.0; 4], [1.0, 2.0, 3.0, 4.0]] {
            assert!(
                area([0.0, 0.0, bad, 10.0], radii).outline().is_err(),
                "{bad}"
            );
        }
    }
}

#[test]
fn the_largest_circles_match_the_reference() {
    let mut random = Random(97);
    let max = f64::from(MAX_COORDINATE_TEXELS);
    for index in 0..200 {
        let edge = max - f64::from(random.within(0, 1 << 24)) / 1_000.0;
        let edges = [-edge, -edge + 0.3, edge, edge - 0.1];
        let radius = f64::from(random.within(1 << 18, 1 << 21));
        let segment = area(edges, [radius; 4]).outline().unwrap()[index % 4 * 2];
        let points = segment.points();
        // A point near the arc, from the angle's tangent of half.
        let half = f64::from(random.within(1, 999)) / 1_000.0;
        let (sin, cos) = (
            2.0 * half / (1.0 + half * half),
            (1.0 - half * half) / (1.0 + half * half),
        );
        let reach = radius.min(edge) * 256.0;
        let near = [(0, 1.0 - sin), (1, 1.0 - cos)].map(|(axis, share)| {
            let corner = points[1][axis];
            let inward = if corner < 0 { share } else { -share };
            (f64::from(corner) + inward * reach) as i32 / 256
        });
        let [columns, rows] =
            near.map(|v| (v - 20).max(-MAX_COORDINATE_TEXELS)..(v + 20).min(MAX_COORDINATE_TEXELS));
        let grid = Grid::of(&segment, &window(columns, rows));
        let mut covered = 0;
        for ([column, row], pass, winding) in grid.samples() {
            let point = sample_point(column, row, pass);
            assert_eq!(
                winding,
                loop_winding(&segment, point).unwrap(),
                "{segment:?}"
            );
            covered += usize::from(winding != 0);
        }
        assert!(
            covered > 0 && covered < grid.windings.len() * PASS_COUNT,
            "{segment:?} {near:?}"
        );
    }
}

#[test]
#[ignore = "prints times, run by hand in a release build"]
fn time_per_arc_row() {
    for radius in [16.0, 64.0, 400.0] {
        let corners = (0..64).flat_map(|index| {
            let edge = 0.37 * f64::from(index);
            let edges = [edge, edge, edge + 900.0, edge + 900.0];
            let outline = area(edges, [radius; 4]).outline().unwrap();
            outline.into_iter().step_by(2)
        });
        print_time(
            &format!("circles, radius {radius}"),
            &corners.collect::<Vec<_>>(),
        );
    }
}

#[test]
fn an_uneven_ellipse_holds_the_samples_within_its_half_axes() {
    let mut random = Random(131);
    for _ in 0..200 {
        let mut between = |low: i32, high: i32| f64::from(random.within(low, high)) / 64.0;
        let [left, top] = [between(-256, 256), between(-256, 256)];
        let [width, height] = [between(20, 1_500), between(20, 1_500)];
        let outline = RoundedRect {
            radii_down: [height / 2.0; 4],
            ..area([left, top, left + width, top + height], [width / 2.0; 4])
        };
        let outline = outline.outline().unwrap();
        assert!(is_circular(&outline));
        assert_fan_and_rows(std::slice::from_ref(&outline));
        let points: Vec<GridPoint> = outline.iter().flat_map(|s| s.points().to_vec()).collect();
        for (texel, pass, _) in Grid::new(&window_around(&points)).samples() {
            let point = sample_point(texel[0], texel[1], pass);
            let [x, y] = point.map(|v| v as f64 / 256.0);
            let across = (x - left - width / 2.0) / (width / 2.0);
            let down = (y - top - height / 2.0) / (height / 2.0);
            let distance = across * across + down * down;
            if (distance - 1.0).abs() < 1e-9 {
                continue;
            }
            let winding = outline_winding(std::slice::from_ref(&outline), point).unwrap();
            assert_eq!(
                winding != 0,
                distance < 1.0,
                "{width} {height} {texel:?} {pass}"
            );
        }
    }
}
