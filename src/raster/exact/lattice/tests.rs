use super::*;

const CANVAS: [u32; 2] = [5760, 4280];
const RADIUS: u32 = 216;
/// `[x0, y0, x1, y1]` and the corner radius of dashstack's card 0:20275 with the offset of its shadow, in canvas texels.
const CARD: ([f64; 4], f64) = ([484.0, 3360.0, 5668.0, 5040.0], 56.0);

fn card() -> Silhouette {
    let ([x0, y0, x1, y1], radius) = CARD;
    let corners = [
        (x1 - radius, y0 + radius, -90.0_f64),
        (x1 - radius, y1 - radius, 0.0),
        (x0 + radius, y1 - radius, 90.0),
        (x0 + radius, y0 + radius, 180.0),
    ];
    let points: Vec<GridPoint> = corners
        .into_iter()
        .flat_map(|(x, y, from)| {
            (0..=90).map(move |step| {
                let (sin, cos) = (from + f64::from(step)).to_radians().sin_cos();
                [x + radius * cos, y + radius * sin].map(|v| (v * 256.0).round() as i32)
            })
        })
        .collect();
    let next = points.iter().cycle().skip(1);
    let lines = points.iter().zip(next).map(|(a, b)| [*a, *b]).collect();
    Silhouette::new(lines, false)
}

fn shadow(color: [u8; 4]) -> LatticeShadow {
    LatticeShadow::new(card(), color, RADIUS, CANVAS.map(Some)).unwrap()
}

#[test]
fn texels_equal_the_model_that_was_scored_on_the_goldens() {
    let shadow = shadow([0, 0, 0, 13]);
    // Alpha in bytes, from the numpy model.
    for (x, y, alpha) in [
        (440, 3300, 1.0),
        (452, 3340, 2.0),
        (484, 3360, 3.0),
        (500, 3372, 4.0),
        (511, 3328, 3.0),
        (512, 3328, 3.0),
        (3000, 3250, 1.9942),
        (3000, 3359, 6.1766),
        (5660, 3400, 4.2635),
        (5700, 3330, 2.0),
        (5632, 3300, 2.0),
        (5759, 3500, 2.0),
        (300, 4200, 0.0),
        (420, 4279, 3.0),
    ] {
        let [r, g, b, a] = shadow.tables(x..x + 1, y..y + 1).evaluate(0, 0);
        assert!((a * 255.0 - alpha).abs() < 2e-3, "{x}, {y}: {}", a * 255.0);
        assert_eq!([r, g, b], [0.0; 3]);
    }
}

#[test]
fn any_part_of_the_canvas_reads_the_same_values() {
    let shadow = shadow([5, 9, 5, 40]);
    let whole = shadow.tables(300..1100, 3100..3700);
    let part = shadow.tables(500..530, 3300..3600);
    for (column, row) in [(0, 0), (11, 27), (12, 28), (29, 299), (13, 284)] {
        let expected = whole.evaluate(column + 200, row + 200);
        assert_eq!(part.evaluate(column, row), expected, "{column}, {row}");
    }
}

#[test]
fn deep_inside_a_shape_the_shadow_has_its_own_colour() {
    let color = [255, 128, 1, 255];
    let tables = shadow(color).tables(2000..2001, 4100..4101);
    let shown = tables.evaluate(0, 0).map(|v| (v * 255.0).round() as u8);
    assert_eq!(shown, color);
}

#[test]
fn an_edge_on_a_whole_texel_takes_the_row_above_and_loses_its_last() {
    let square = [[0, 0], [2560, 0], [2560, 2560], [0, 2560]];
    let lines = (0..4).map(|i| [square[i], square[(i + 1) % 4]]).collect();
    let square = Silhouette::new(lines, true);
    assert!(square.spans(-2).is_empty());
    for row in [-1, 0, 8] {
        assert_eq!(square.spans(row), std::slice::from_ref(&(0..10)), "{row}");
    }
    assert!(square.spans(9).is_empty());
}

#[test]
fn kernels_keep_a_constant_and_taps_lie_beside_their_cell() {
    for (tile, end) in [(0, Some(5760)), (11, Some(5760)), (3, None)] {
        let axis = Axis::new(tile, 216, end);
        assert_eq!(axis.weights().iter().sum::<u32>(), WEIGHT_ONE);
        for cell in [0, 1, axis.cells - 1] {
            let taps = axis.taps(cell);
            let weight: u32 = taps.iter().map(|(_, weight)| weight).sum();
            assert_eq!(i64::from(weight), 8 * axis.cells);
        }
    }
    // The last tile of this canvas is 128 texels wide.
    assert_eq!(Axis::new(11, 216, Some(5760)).cells, 83);
    assert_eq!(Axis::new(0, 216, None).cells, 140);
}

#[test]
fn a_tile_of_one_value_equals_its_blur() {
    for part in [0_u8, 1, 13, 128, 254, 255] {
        let weights = Axis::new(0, 216, None).weights();
        let hard = vec![part; (weights.len() + 9) * (weights.len() + 4)];
        let out = blurred(&hard, weights.len() + 9, &[weights.clone(), weights]);
        assert!(out.iter().all(|value| *value == part), "{part}");
    }
}
