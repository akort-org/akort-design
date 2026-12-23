use tiny_skia::PremultipliedColorU8;

use super::*;
use crate::limits::RequestMemoryBudget;

fn image(width: u32, height: u32, rgb: impl Fn(u32, u32) -> [u8; 3]) -> Pixmap {
    let mut pixmap = Pixmap::new(width, height).unwrap();
    for (index, px) in (0..).zip(pixmap.pixels_mut()) {
        let [r, g, b] = rgb(index % width, index / width);
        *px = PremultipliedColorU8::from_rgba(r, g, b, 255).unwrap();
    }
    pixmap
}

fn image_kind(
    scale_mode: ImageScaleMode,
    scaling_factor: f32,
    image_transform: Option<Transform2D>,
) -> PaintKind {
    PaintKind::Image {
        asset_hash: String::new(),
        scale_mode,
        image_transform,
        scaling_factor,
        filters: None,
    }
}

fn fill() -> PaintKind {
    image_kind(ImageScaleMode::Fill, 1.0, None)
}

/// Fills a node that is as large as the canvas, with four taps, and checks that all memory is given back.
fn draw(
    img: &Pixmap,
    (width, height): (u32, u32),
    paint: &Paint,
    transform: Transform,
    rows: Option<(u32, u32)>,
) -> Pixmap {
    let budget = RequestMemoryBudget::default();
    let (node_w, node_h) = (width as f32, height as f32);
    let mut pixmap = Pixmap::new(width, height).unwrap();
    let area = Rect::from_xywh(0.0, 0.0, node_w, node_h).unwrap();
    let mut target = FillTarget {
        pixmap: &mut pixmap,
        path: &PathBuilder::from_rect(area),
        fill_rule: FillRule::Winding,
        transform,
        node_w,
        node_h,
        clip_mask: None,
        rows,
        budget: &budget,
    };
    let mut diagnostics = Vec::new();
    paint_fill(&mut target, paint, "n1", Some(img), true, &mut diagnostics).unwrap();
    assert_eq!(budget.current_bytes(), 0);
    pixmap
}

fn draw_kind(img: &Pixmap, size: (u32, u32), kind: PaintKind) -> Vec<[u8; 4]> {
    let paint = Paint {
        kind,
        ..Paint::default()
    };
    let out = draw(img, size, &paint, Transform::identity(), None);
    out.data().as_chunks::<4>().0.to_vec()
}

#[test]
fn an_eightfold_reduction_averages_exactly_the_four_taps() {
    // Pixel 0 reads texels (3,1) (7,3) (1,5) (5,7); pixel 1 reads the same ones 8 to the right.
    let img = image(16, 8, |x, y| {
        let blue = match (x, y) {
            (3, 1) | (7, 3) => 200,
            (9, 5) => 3,
            _ => 0,
        };
        [x as u8 * 10, y as u8 * 10, blue]
    });
    let expected = [[40, 40, 100, 255], [120, 40, 1, 255]];
    assert_eq!(draw_kind(&img, (2, 1), fill()), expected);
    let poster = PaintKind::Video {
        video_hash: String::new(),
        poster_hash: Some(String::new()),
    };
    assert_eq!(draw_kind(&img, (2, 1), poster), expected);
}

#[test]
fn taps_average_across_texel_edges_of_enlarged_images_and_copy_at_own_size() {
    // At 1.5x the texel edge halves pixel 1: two taps read each side.
    let img = image(2, 2, |x, _| [x as u8 * 200, 0, 0]);
    let row = [[0, 0, 0, 255], [100, 0, 0, 255], [200, 0, 0, 255]];
    assert_eq!(draw_kind(&img, (3, 3), fill()), row.repeat(3));
    assert_eq!(draw_kind(&img, (2, 2), fill()), [row[0], row[2]].repeat(2));
}

#[test]
fn taps_repeat_tiles_and_extend_the_edges_of_other_images() {
    for (position, padded, repeated) in [(-4.25, 0, 3), (-0.5, 0, 3), (3.9, 3, 3), (5.2, 3, 1)] {
        assert_eq!(texel_index(position, 4, false), padded, "{position}");
        assert_eq!(texel_index(position, 4, true), repeated, "{position}");
    }

    let img = image(4, 4, |x, _| [x as u8 * 40, 0, 0]);
    let reds = |size, kind| -> Vec<u8> {
        let out = draw_kind(&img, size, kind);
        out.iter().map(|px| px[0]).collect()
    };
    let tile = image_kind(ImageScaleMode::Tile, 0.25, None);
    assert_eq!(reds((2, 1), tile), [60, 60]);
    let mut left_half = Transform2D::identity();
    left_half.m00 = 2.0;
    let crop = image_kind(ImageScaleMode::Crop, 1.0, Some(left_half));
    assert_eq!(reds((2, 1), crop), [60, 120]);
    let fit = image_kind(ImageScaleMode::Fit, 1.0, None);
    assert_eq!(reds((1, 1), fit), [60]);
}

#[test]
fn minified_fills_keep_rows_opacity_and_custom_blending() {
    let img = image(16, 128, |x, y| [x as u8 * 8, y as u8, 90]);
    let mut paint = Paint {
        kind: fill(),
        ..Paint::default()
    };
    let identity = Transform::identity();
    let whole = draw(&img, (2, 16), &paint, identity, None);
    let band = draw(&img, (2, 16), &paint, identity, Some((6, 10)));
    assert_eq!(whole.data()[6 * 8..10 * 8], band.data()[6 * 8..10 * 8]);

    paint.blend_mode = BlendMode::LinearDodge;
    let blended = draw(&img, (2, 16), &paint, identity, None);
    for (a, b) in whole.data().iter().zip(blended.data()) {
        assert!(a.abs_diff(*b) <= 1, "{a} {b}");
    }

    paint.blend_mode = BlendMode::Normal;
    paint.opacity = 0.5;
    let faint = draw(&img, (2, 16), &paint, identity, None);
    assert!(
        faint
            .pixels()
            .iter()
            .all(|px| (127..=128).contains(&px.alpha()))
    );
}

#[test]
fn a_flattened_image_paints_nothing() {
    let img = image(4, 4, |_, _| [255; 3]);
    let paint = Paint {
        kind: fill(),
        ..Paint::default()
    };
    let out = draw(&img, (2, 2), &paint, Transform::from_scale(0.0, 1.0), None);
    assert!(out.data().iter().all(|&v| v == 0));
}

#[test]
fn the_shorter_axis_decides_minification_and_the_longer_one_coverage() {
    let stretch = || image_kind(ImageScaleMode::Crop, 1.0, None);
    let video = || PaintKind::Video {
        video_hash: String::new(),
        poster_hash: None,
    };
    let tile = || image_kind(ImageScaleMode::Tile, 0.5, None);
    for (name, kind, node_size, scale, is_minified, covers) in [
        ("own size", fill(), [8.0, 8.0], 1.0, false, true),
        ("doubled canvas", fill(), [8.0, 8.0], 2.0, false, false),
        ("halved", fill(), [8.0, 8.0], 0.5, true, true),
        ("uneven", stretch(), [16.0, 4.0], 1.0, true, false),
        ("poster", video(), [4.0, 4.0], 1.0, true, true),
        ("tile", tile(), [8.0, 8.0], 1.0, true, false),
        ("solid", PaintKind::default(), [4.0, 4.0], 1.0, false, false),
    ] {
        let canvas = Transform::from_scale(scale, scale);
        let size = [8.0, 8.0];
        let minified = kind.is_minified(node_size, canvas, size);
        let covered = kind.thumbnail_covers(node_size, canvas, size);
        assert_eq!((minified, covered), (is_minified, covers), "{name}");
    }
}
