use super::*;

/// A node with its image, the level it reads, and samples as pass, canvas texel and image texel, by exact fractions.
const PLACES: &str = include_str!("places.txt");

fn image(size: [u32; 2]) -> ImageLevels {
    ImageLevels::new(size).unwrap()
}

fn upright(placement: ImagePlacement) -> (ImagePlacement, QuarterTurns) {
    (placement, QuarterTurns::default())
}

/// An upright node on a canvas of two texels per unit.
fn at([x, y]: [f64; 2]) -> Affine {
    Affine::new([2.0, 0.0, 0.0, 2.0, x, y])
}

fn space(
    corner: [f64; 2],
    node: [f32; 2],
    size: [u32; 2],
    placement: ImagePlacement,
) -> ImageSpace {
    ImageSpace::new(at(corner), node, image(size), placement).unwrap()
}

fn numbers(text: &str) -> Vec<f64> {
    let words = text.split_whitespace();
    words.map(|word| word.parse().unwrap()).collect()
}

fn parsed(head: &str) -> (Affine, [f32; 2], ImageLevels, ImagePlacement) {
    let (mode, rest) = head.split_once(' ').unwrap();
    let values = numbers(rest);
    let &[
        sx,
        sy,
        x,
        y,
        w,
        h,
        image_w,
        image_h,
        tile,
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    ] = values.as_slice()
    else {
        panic!("{head}");
    };
    let placement = match mode {
        "FILL" => ImagePlacement::Fill,
        "FIT" => ImagePlacement::Fit,
        "STRETCH" => ImagePlacement::Stretch,
        "CROP" => ImagePlacement::Crop(Affine::new([m00, m10, m01, m11, m02, m12])),
        "TILE" => ImagePlacement::Tile(tile as f32),
        other => panic!("{other}"),
    };
    let node_to_canvas = Affine::new([sx, 0.0, 0.0, sy, x, y]);
    let size = [image_w as u32, image_h as u32];
    (node_to_canvas, [w as f32, h as f32], image(size), placement)
}

#[test]
fn places_equal_the_exact_fractions() {
    let (mut samples, mut empty) = (0, 0);
    for line in PLACES.lines() {
        let parts: Vec<&str> = line.split(" | ").collect();
        let (node, node_size, image, placement) = parsed(parts[0]);
        let space = ImageSpace::new(node, node_size, image, placement).unwrap();
        let level = [space.level, space.size[0], space.size[1]].map(f64::from);
        assert_eq!(level.to_vec(), numbers(parts[1]), "{}", parts[0]);
        for sample in parts[2].split(" , ") {
            let &[pass, x, y, u, v] = numbers(sample).as_slice() else {
                panic!("{sample}");
            };
            let expected = (u >= 0.0).then_some([u as u32, v as u32]);
            let found = space.texel([x as i32, y as i32], pass as usize);
            assert_eq!(found, expected, "{} {sample}", parts[0]);
            samples += 1;
            empty += u32::from(expected.is_none());
        }
    }
    assert_eq!((PLACES.lines().count(), samples), (32, 960));
    assert!(empty > 20);
}

/// The texel of a sample by fractions, without the fixed point; the line is moved off the edges as [`Line::settled_by`] does.
fn exact_texel(line: Line, distance: i64, size: u32, rule: EdgeRule) -> i128 {
    let Line {
        slope,
        offset,
        denominator,
    } = line.settled_by(size, rule).unwrap();
    let place = (slope * i128::from(distance) + offset) << PLACE_BITS;
    (place.div_euclid(denominator) * i128::from(size)) >> PLACE_BITS
}

#[test]
fn the_fixed_point_is_exact_across_the_largest_nodes_and_images() {
    let units = i64::from(UNITS_PER_TEXEL);
    // Nodes up to the longest canvas of 32,768 texels, images up to the longest that is decoded.
    for (side, size) in [
        (32_768 * units, 16_384),
        (32_768 * units - 1, 16_383),
        (32_767 * units + 255, 1),
        (-80 * units, 512),
        (3, 16_384),
        (10_007, 4_099),
    ] {
        let [line, _] = lines([side; 2], [40.0; 2], [size; 2], ImagePlacement::Fill).unwrap();
        for rule in [EdgeRule::Upper, EdgeRule::LowerUnlessExact] {
            let settled = line.settled_by(size, rule).unwrap();
            let map = AxisMap {
                corner: 0,
                step: fixed_fraction(settled.slope, settled.denominator),
                start: fixed_fraction(settled.offset, settled.denominator),
                inside: settled.inside(),
                is_mirrored: settled.slope < 0,
            };
            let stride = (side.unsigned_abs() / 50_000).max(1) as usize;
            for step in (0..=side.unsigned_abs() + 2).step_by(stride) {
                let distance = side.signum() * (step as i64 - 1);
                let exact = exact_texel(line, distance, size, rule);
                let found = map.texel(map.start, distance as i32, size, false);
                assert_eq!(found.is_inside, (0..size.into()).contains(&exact));
                let nearest = exact.clamp(0, i128::from(size) - 1);
                assert_eq!(i128::from(found.texel), nearest, "{side} {size} {distance}");
            }
        }
    }
}

#[test]
fn a_sample_on_an_edge_takes_the_lower_texel_unless_the_factor_is_exact() {
    // 6.4 texels per canvas texel: the first sample of texel 6 lies at 6.25 * 6.4 = 40.
    let inexact = space([0.0; 2], [40.0; 2], [512; 2], ImagePlacement::Fill);
    let column = |space: ImageSpace, x: i32, pass: usize| space.texel([x, 9], pass).unwrap()[0];
    assert_eq!(column(inexact, 5, 2), 32);
    assert_eq!(column(inexact, 5, 3), 35);
    let edge = |x: i32, pass: usize| {
        let sixteenths = 16 * x + i32::from(SAMPLE_OFFSETS_SIXTEENTHS[pass][0]);
        (sixteenths * 64) % 160 == 0
    };
    let on_edges: Vec<_> = (0..80)
        .flat_map(|x| (0..4).map(move |pass| (x, pass)))
        .filter(|&(x, pass)| edge(x, pass))
        .collect();
    assert_eq!(on_edges.len(), 64);
    for &(x, pass) in &on_edges {
        let sixteenths = 16 * x + i32::from(SAMPLE_OFFSETS_SIXTEENTHS[pass][0]);
        assert_eq!(column(inexact, x, pass), (sixteenths * 64 / 160) as u32 - 1);
    }
    // 8 texels per canvas texel: 1/64 is exact in f32.
    let exact = space([0.0; 2], [32.0; 2], [512; 2], ImagePlacement::Fill);
    for x in 0..64 {
        assert_eq!(column(exact, x, 0), 8 * x as u32 + 3);
        assert_eq!(column(exact, x, 3), 8 * x as u32 + 5);
    }
}

#[test]
fn tiles_keep_their_fractional_size_far_from_the_corner() {
    // 25.6 px per tile, as on the sds cards: 51.2 canvas texels or 160 texels of the image.
    let tiled = space([0.0; 2], [5000.0; 2], [160; 2], ImagePlacement::Tile(0.16));
    assert!(tiled.repeats && tiled.level == 0);
    for x in (0..10_000).step_by(7) {
        let place = (f64::from(x) + 6.0 / 16.0) / (f64::from(0.16_f32) * 2.0);
        let expected = (place.floor() as u32) % 160;
        assert_eq!(tiled.texel([x, 0], 0).unwrap()[0], expected, "{x}");
    }
}

#[test]
fn a_tile_below_one_texel_still_wraps_at_the_sample() {
    let tiled = space([0.0; 2], [50.0; 2], [16, 8], ImagePlacement::Tile(0.02));
    for x in 0..100 {
        let place = (f64::from(x) + 6.0 / 16.0) / (f64::from(0.02_f32) * 2.0);
        assert_eq!(
            tiled.texel([x, 0], 0).unwrap()[0],
            place.floor() as u32 % 16
        );
    }
    let before = tiled.texel([-1, -1], 0).unwrap();
    assert_eq!(before, [(-15.625_f64).rem_euclid(16.0) as u32, 2]);
}

#[test]
fn only_a_fitted_image_is_empty_beside_itself() {
    let node = [100.0, 50.0];
    let fitted = space([0.0; 2], node, [64; 2], ImagePlacement::Fit);
    assert_eq!(fitted.texel([49, 10], 1), None);
    assert!(fitted.texel([50, 10], 1).is_some());
    assert_eq!(fitted.texel([150, 10], 1), None);
    let filled = space([0.0; 2], node, [64; 2], ImagePlacement::Fill);
    assert_eq!(filled.texel([-9, 10], 1).unwrap()[0], 0);
    assert_eq!(filled.texel([900, 10], 1).unwrap()[0], 63);
}

#[test]
fn a_turned_node_reads_the_texel_under_the_sample() {
    let quarter = Affine::new([0.0, 2.0, -2.0, 0.0, 200.0, 10.0]);
    let turned =
        ImageSpace::new(quarter, [100.0; 2], image([50; 2]), ImagePlacement::Fill).unwrap();
    assert!(matches!(turned.position, ImagePosition::Turned(_)));
    // Two canvas texels per unit and half a texel of the image per unit.
    assert_eq!(turned.texel([199, 10], 0), Some([0, 0]));
    assert_eq!(turned.texel([199, 209], 0), Some([49, 0]));
    assert_eq!(turned.texel([1, 11], 0), Some([0, 49]));
    let skewed = ImagePlacement::Crop(Affine::new([1.0, 0.2, 0.0, 1.0, 0.0, 0.0]));
    let cropped = space([0.0; 2], [100.0; 2], [50; 2], skewed);
    assert!(matches!(cropped.position, ImagePosition::Turned(_)));
}

#[test]
fn the_stronger_reduction_picks_the_level() {
    let full = [2048, 2048];
    let level = |node| space([0.0; 2], node, full, ImagePlacement::Stretch).level;
    assert_eq!(level([512.0, 512.0]), 1);
    assert_eq!(level([512.0, 256.0]), 2);
    assert_eq!(level([256.0, 512.0]), 2);
    let turned = Affine::rotate(0.5) * Affine::scale(2.0);
    let node = ImageSpace::new(turned, [256.5; 2], image(full), ImagePlacement::Fill).unwrap();
    assert_eq!(node.level, 1);
}

#[test]
fn nodes_and_placements_without_area_have_no_space() {
    let node = |size, placement| ImageSpace::new(at([3.0, 4.0]), size, image([9; 2]), placement);
    for scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        assert_eq!(
            node([10.0; 2], ImagePlacement::Tile(scale)),
            None,
            "{scale}"
        );
    }
    for crop in [
        [0.0; 6],
        [f64::NAN; 6],
        [f64::INFINITY, 0.0, 0.0, 1.0, 0.0, 0.0],
    ] {
        let crop = ImagePlacement::Crop(Affine::new(crop));
        assert_eq!(node([10.0; 2], crop), None, "{crop:?}");
    }
    let collapsed = Affine::new([0.0, 0.0, 0.0, 2.0, 1.0, 1.0]);
    let space = ImageSpace::new(collapsed, [10.0; 2], image([9; 2]), ImagePlacement::Fill);
    assert_eq!(space, None);
}

#[test]
fn a_filtered_image_blends_its_texels_and_is_empty_beside_a_crop() {
    let sampling = (ImageSampling::Cubic { texels_per_px: 2 }, [0; 2]);
    // Two texels over 40 canvas texels, black and white.
    let space = |placement| {
        let levels = image([2, 1]);
        ImageSpace::sampled(
            Affine::IDENTITY,
            [40.0, 20.0],
            levels,
            upright(placement),
            sampling,
        )
        .unwrap()
    };
    let read = |space: &ImageSpace, x: i32| {
        let kernel = space.cubic.unwrap();
        let texel = |x: u32, _: u32| [255 * x as u8, 0, 0, 255];
        space.filtered(&kernel, ([x, 10], 0), texel)
    };
    let fill = space(ImagePlacement::Fill);
    let across: Vec<f32> = (0..40).map(|x| read(&fill, x).unwrap()[0]).collect();
    assert!(across.is_sorted(), "{across:?}");
    assert_eq!((across[0], across[39]), (0.0, 1.0));
    assert!((0.3..0.5).contains(&across[19]), "{}", across[19]);
    // Both canvas texels of a pixel take the same mean.
    assert!(across.as_chunks::<2>().0.iter().all(|[a, b]| a == b));

    // Colours are filtered as they are and take their alpha last.
    let kernel = fill.cubic.unwrap();
    let clear = |_: u32, _: u32| [255, 0, 0, 128];
    let half = fill.filtered(&kernel, ([19, 10], 0), clear).unwrap();
    assert!(
        (half[0] - 128.0 / 255.0).abs() < 1e-5 && half[0] == half[3],
        "{half:?}"
    );

    let doubled = Affine::new([2.0, 0.0, 0.0, 1.0, -0.5, 0.0]);
    let crop = space(ImagePlacement::Crop(doubled));
    assert_eq!(read(&crop, 4), None);
    assert!(read(&crop, 20).is_some());

    // In a layer single texels are read, and beside a crop none as well.
    let layer = (sampling.0.in_a_layer(), [0; 2]);
    let nearest = ImageSpace::sampled(
        Affine::IDENTITY,
        [40.0, 20.0],
        image([2, 1]),
        upright(ImagePlacement::Crop(doubled)),
        layer,
    );
    let nearest = nearest.unwrap();
    assert_eq!((nearest.cubic, nearest.level), (None, 0));
    assert_eq!(nearest.texel([4, 10], 0), None);
}

#[test]
fn a_sample_just_past_an_edge_reads_the_texel_before_it() {
    // The photo of a product card of dashstack at 2x: 824 x 656 px of an image of 1200 x 630 texels, whose
    // samples lie 1/5248 texel past the edges at 653 and 368, and 3/5248 past those at 444, 759, 159 and 474.
    let node_to_canvas = Affine::scale(4.0);
    let image = ImageLevels::new([1200, 630]).unwrap();
    let space =
        ImageSpace::new(node_to_canvas, [412.0, 328.0], image, ImagePlacement::Fill).unwrap();
    assert_eq!(space.level, 0);
    let edges = |axis: usize| {
        let mut found = Vec::new();
        for place in 0..[1648, 1312][axis] {
            for (pass, offset) in SAMPLE_OFFSETS_SIXTEENTHS.iter().enumerate() {
                let steps = f64::from(place) + f64::from(offset[axis]) / 16.0;
                let middle = [824.0, 656.0][axis];
                let exact = (steps - middle) * 630.0 / 1312.0 + [600.0, 315.0][axis];
                let past = exact - exact.round();
                if (0.0..6e-4).contains(&past) {
                    let mut at = [0; 2];
                    at[axis] = place;
                    let texel = space.texel(at, pass).unwrap()[axis];
                    found.push((exact.round() as u32, f64::from(texel) < exact.round()));
                }
            }
        }
        found.sort_unstable();
        found
    };
    let read =
        |edges: &[(u32, bool)], edge: u32| edges.iter().find(|(at, _)| *at == edge).unwrap().1;
    let (across, down) = (edges(0), edges(1));
    assert!(read(&across, 653) && read(&down, 368));
    assert!(!read(&across, 444) && !read(&across, 759));
    assert!(!read(&down, 159) && !read(&down, 474));
}

#[test]
fn the_corners_of_a_filtered_picture_lie_on_the_grid_of_the_output() {
    // Cell `fill-pos` at 2x: 524.3 lies at 1048.6 output pixels, which are 1048 and 154 of 256.
    let node_to_canvas = Affine::new([4.0, 0.0, 0.0, 4.0, 4.0 * 524.3, 4.0 * 20.3]);
    let levels = image([128, 96]);
    let place = |sampling| {
        let fill = upright(ImagePlacement::Fill);
        let space = ImageSpace::sampled(node_to_canvas, [104.0, 100.0], levels, fill, sampling);
        space.unwrap()
    };
    let filtered = place((ImageSampling::Cubic { texels_per_px: 2 }, [0; 2]));
    let ImagePosition::Turned(space) = filtered.position else {
        panic!("{filtered:?}");
    };
    let corner = 2.0 * (1048.0 + 154.0 / 256.0);
    // The picture is cut at the left, so the node begins at this part of it.
    let left = (128.0 - 104.0 * 96.0 / 100.0) / 2.0 / 128.0;
    let found = space.at([corner, 200.0])[0];
    assert!((found - left as f32).abs() < 1e-6, "{found} {left}");
    // Single texels keep the grid of the canvas.
    let nearest = place((ImageSampling::NearestOfWhole, [0; 2]));
    assert!(matches!(nearest.position, ImagePosition::Upright(_)));
}

/// Rows of canvas texels in which a sample lies on the edge of a texel, by the pass, and whether Figma reads the upper one.
type TieRows = &'static [(i32, usize, bool)];

/// Avatars of sds, photos of 512 texels, that cross the border of a tile of 512 canvas texels: corner, side, column and rows below the border.
///
/// Pixels of the exports decide each of them.
const AVATARS: [([f64; 2], f32, i32, TieRows); 4] = [
    // 348:13347 at (1288, 743), below row 1536.
    (
        [2576.0, 1486.0],
        40.0,
        2616,
        &[
            (1536, 2, false),
            (1537, 3, false),
            (1539, 0, true),
            (1540, 1, true),
            (1541, 2, false),
            (1542, 3, false),
            (1544, 0, true),
            (1545, 1, true),
            (1549, 0, true),
            (1550, 1, true),
            (1554, 0, false),
            (1555, 1, true),
            (1559, 0, false),
            (1560, 1, true),
            (1561, 2, false),
        ],
    ),
    // The same screen at (1288, 230), below row 512.
    (
        [2576.0, 460.0],
        40.0,
        2616,
        &[
            (513, 0, false),
            (514, 1, false),
            (515, 2, true),
            (516, 3, true),
            (520, 2, true),
            (521, 3, true),
            (525, 2, true),
            (526, 3, true),
            (530, 2, false),
            (531, 3, true),
            (535, 2, false),
        ],
    ),
    // 4317:11295 at (16, 760), below row 1536, in the upper triangle.
    (
        [32.0, 1520.0],
        24.0,
        78,
        &[
            (1536, 3, false),
            (1537, 2, false),
            (1539, 3, false),
            (1542, 0, false),
            (1542, 3, false),
            (1543, 2, false),
            (1550, 1, false),
        ],
    ),
    // In its lower triangle.
    (
        [32.0, 1520.0],
        24.0,
        34,
        &[
            (1536, 3, true),
            (1537, 2, true),
            (1538, 1, false),
            (1542, 0, false),
            (1542, 3, true),
            (1543, 2, true),
            (1557, 3, true),
            (1561, 2, false),
            (1563, 3, true),
        ],
    ),
];

#[test]
fn a_sample_on_an_edge_reads_what_the_card_interpolates_in_its_tile() {
    for (corner, side, column, rows) in AVATARS {
        let space = space(corner, [side; 2], [512; 2], ImagePlacement::Fill);
        for &(row, pass, is_upper) in rows {
            let sixteenths =
                16 * (row - corner[1] as i32) + i32::from(SAMPLE_OFFSETS_SIXTEENTHS[pass][1]);
            let edge = sixteenths * 512 / (32 * side as i32);
            assert_eq!(edge * 32 * side as i32, sixteenths * 512, "{row} is no tie");
            let found = space.texel([column, row], pass).unwrap()[1] as i32;
            assert_eq!(
                found,
                edge - i32::from(!is_upper),
                "{corner:?} {column} {row} {pass}"
            );
        }
    }
}

#[test]
fn a_fitted_image_reads_the_lower_texel_on_an_edge() {
    let node = [2576.0, 1486.0];
    let fitted = space(node, [40.0; 2], [512; 2], ImagePlacement::Fit);
    let filled = space(node, [40.0; 2], [512; 2], ImagePlacement::Fill);
    assert!(fitted.card.is_none() && filled.card.is_some());
    let row = |space: ImageSpace| space.texel([2616, 1539], 0).unwrap()[1];
    assert_eq!((row(fitted), row(filled)), (339, 340));
}

#[test]
fn an_image_is_turned_before_it_is_placed() {
    // Red and green of Figma's cells `im-turn90`, `180` and `270` at 1x: pixels 0 to 2 of the rows 0 and 1.
    let cells = [
        (
            90.0,
            [
                [[36, 190], [36, 188], [36, 186]],
                [[38, 190], [38, 188], [38, 186]],
            ],
        ),
        (
            180.0,
            [
                [[226, 190], [224, 190], [222, 190]],
                [[226, 188], [224, 188], [222, 188]],
            ],
        ),
        (
            270.0,
            [
                [[218, 0], [218, 2], [218, 4]],
                [[216, 0], [216, 2], [216, 4]],
            ],
        ),
    ];
    let node_to_canvas = Affine::scale(2.0);
    for (degrees, rows) in cells {
        let placed = (
            ImagePlacement::Fill,
            QuarterTurns::of_degrees(degrees).unwrap(),
        );
        let of = |sampling| {
            let levels = image([128, 96]);
            let sampling = (sampling, [0; 2]);
            ImageSpace::sampled(node_to_canvas, [100.0, 96.0], levels, placed, sampling).unwrap()
        };
        let filtered = of(ImageSampling::Cubic { texels_per_px: 2 });
        let nearest = of(ImageSampling::Nearest);
        // Both channels of the photo rise by 2 per texel here.
        let texel = |x: u32, y: u32| [2 * x as u8, 2 * y as u8, 0, 255];
        for (y, row) in rows.into_iter().enumerate() {
            for (x, figma) in row.into_iter().enumerate() {
                let canvas = [2 * x as i32, 2 * y as i32];
                let passes = (0..4).map(|pass| {
                    let kernel = filtered.cubic.unwrap();
                    filtered.filtered(&kernel, (canvas, pass), texel).unwrap()
                });
                let sums = passes.fold([0.0; 2], |sum, one| [sum[0] + one[0], sum[1] + one[1]]);
                for (sum, figma) in sums.into_iter().zip(figma) {
                    let found = sum / 4.0 * 255.0;
                    assert!(
                        (found - figma as f32).abs() <= 1.0,
                        "{degrees} {x} {y}: {found} {figma}"
                    );
                }
                let [across, down] = nearest.texel(canvas, 0).unwrap();
                assert!(
                    (2 * across as i32 - figma[0]).abs() <= 2,
                    "{degrees} {x} {y}: {across}"
                );
                assert!(
                    (2 * down as i32 - figma[1]).abs() <= 2,
                    "{degrees} {x} {y}: {down}"
                );
            }
        }
    }
    assert!(QuarterTurns::of_degrees(360.0).unwrap().is_none());
    assert_eq!(
        QuarterTurns::of_degrees(-90.0),
        QuarterTurns::of_degrees(270.0)
    );
    assert_eq!(QuarterTurns::of_degrees(45.0), None);
}

#[test]
fn a_filtered_image_on_a_circle_ends_at_the_box_of_its_node() {
    // Cell `fill-24` at 1x: pixel 408, 148 is half covered, and Figma's image reaches it in two of four passes.
    let node_to_canvas = Affine::new([2.0, 0.0, 0.0, 2.0, 2.0 * 396.5, 2.0 * 148.5]);
    let sampling = ImageSampling::Cubic { texels_per_px: 2 };
    for origin in [[0; 2], [700, 290]] {
        let placed = upright(ImagePlacement::Fill);
        let levels = image([128, 96]);
        let sampling = (sampling, [0; 2]);
        let space = ImageSpace::sampled(node_to_canvas, [24.0; 2], levels, placed, sampling);
        let space = space.unwrap().seen_from(origin);
        let drawn = |at: [i32; 2], is_cut: bool| {
            let kernel = space.cubic.unwrap();
            let kernel = CubicKernel { is_cut, ..kernel };
            let at = [at[0] - origin[0], at[1] - origin[1]];
            let passes = [0, 1, 2, 3];
            passes.map(|pass| {
                space
                    .filtered(&kernel, (at, pass), |_, _| [255; 4])
                    .is_some()
            })
        };
        // Offsets of 5, 7, 9 and 11 sixteenths of a pixel against an edge in its middle.
        for texel in [[816, 296], [817, 297]] {
            assert_eq!(drawn(texel, true), [false, false, true, true]);
            assert_eq!(drawn(texel, false), [true; 4]);
        }
        assert_eq!(drawn([816, 344], true), [true, true, false, false]);
        assert_eq!(drawn([792, 320], true), [false, true, false, true]);
        assert_eq!(drawn([840, 320], true), [true, false, true, false]);
        assert_eq!(drawn([816, 298], true), [true; 4]);
    }
}
