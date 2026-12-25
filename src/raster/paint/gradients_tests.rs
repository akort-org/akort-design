use kurbo::Affine;
use tiny_skia::PremultipliedColorU8;

use super::*;
use crate::ir::ImageScaleMode;
use crate::limits::RequestMemoryBudget;
use crate::raster::coverage::{Passes, Shape};
use crate::raster::display_list::{PathData, PathFillRule};
use crate::raster::exact::image_levels::ImageLevels;
use crate::raster::exact::image_levels::ImagePlacement::{self, Crop, Fill, Fit, Tile};

fn image(width: u32, height: u32, rgb: impl Fn(u32, u32) -> [u8; 3]) -> Pixmap {
    let mut pixmap = Pixmap::new(width, height).unwrap();
    for (index, px) in (0..).zip(pixmap.pixels_mut()) {
        let [r, g, b] = rgb(index % width, index / width);
        *px = PremultipliedColorU8::from_rgba(r, g, b, 255).unwrap();
    }
    pixmap
}

/// An image paint; only the space of the image says where it lies.
fn image_paint() -> Paint {
    Paint {
        kind: PaintKind::Image {
            asset_hash: String::new(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
            rotation: 0.0,
        },
        ..Paint::default()
    }
}

/// Fills a node that is as large as the canvas, reading `img` where `placement` puts it, and checks that all memory is given back.
fn draw(
    img: &Pixmap,
    (width, height): (u32, u32),
    paint: &Paint,
    placement: ImagePlacement,
    rows: Option<(u32, u32)>,
) -> Pixmap {
    let budget = RequestMemoryBudget::default();
    let (node_w, node_h) = (width as f32, height as f32);
    let mut pixmap = Pixmap::new(width, height).unwrap();
    let area = PathData::rect([0.0, 0.0, node_w, node_h]);
    let mut target = FillTarget {
        pixmap: &mut pixmap,
        shape: Shape {
            outline: (&area).into(),
            fill_rule: PathFillRule::NonZero,
            place: Transform2D::identity().into(),
        },
        passes: Passes::Mean,
        is_sharp_rect: true,
        place: Transform2D::identity().into(),
        transform: Transform::identity(),
        node_size: [node_w, node_h],
        clip_mask: None,
        rows,
        gradient: None,
        rounding: FigmaRounding::DEFAULT,
        dither: true,
    };
    let mut diagnostics = Vec::new();
    let levels = ImageLevels::new([img.width(), img.height()]).unwrap();
    let node_size = [node_w, node_h];
    let space = ImageSpace::new(Affine::IDENTITY, node_size, levels, placement).unwrap();
    let image = Some(PaintImage::Placed(img, &space));
    paint_fill(&mut target, paint, "n1", image, &mut diagnostics).unwrap();
    assert_eq!(budget.current_bytes(), 0);
    pixmap
}

fn draw_placed(img: &Pixmap, size: (u32, u32), placement: ImagePlacement) -> Vec<[u8; 4]> {
    let out = draw(img, size, &image_paint(), placement, None);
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
    assert_eq!(draw_placed(&img, (2, 1), Fill), expected);
    let poster = Paint {
        kind: PaintKind::Video {
            video_hash: String::new(),
            poster_hash: Some(String::new()),
        },
        ..Paint::default()
    };
    let poster = draw(&img, (2, 1), &poster, Fill, None);
    assert_eq!(poster.data(), expected.concat());
}

#[test]
fn taps_average_across_texel_edges_of_enlarged_images_and_copy_at_own_size() {
    // At 1.5x the texel edge halves pixel 1: two taps read each side.
    let img = image(2, 2, |x, _| [x as u8 * 200, 0, 0]);
    let row = [[0, 0, 0, 255], [100, 0, 0, 255], [200, 0, 0, 255]];
    assert_eq!(draw_placed(&img, (3, 3), Fill), row.repeat(3));
    assert_eq!(draw_placed(&img, (2, 2), Fill), [row[0], row[2]].repeat(2));
}

#[test]
fn taps_repeat_tiles_and_extend_the_edges_of_other_images() {
    let img = image(4, 4, |x, _| [x as u8 * 40, 0, 0]);
    let reds = |size, placement| -> Vec<u8> {
        let out = draw_placed(&img, size, placement);
        out.iter().map(|px| px[0]).collect()
    };
    assert_eq!(reds((2, 1), Tile(0.25)), [60, 60]);
    let wide = Affine::new([2.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    assert_eq!(reds((2, 1), Crop(wide)), [60, 120]);
    assert_eq!(reds((1, 1), Fit), [60]);
}

/// Beside a letterboxed image a sample adds nothing.
#[test]
fn samples_beside_a_letterboxed_image_stay_empty() {
    let img = image(2, 1, |_, _| [200; 3]);
    let out = draw_placed(&img, (3, 3), Fit);
    // The image is 1.5 px high, so its edges cut the first and the last row at a quarter of a pixel.
    let row = |samples: u32| {
        let part = |v: u32| ((v * samples + 2) / 4) as u8;
        [[part(200), part(200), part(200), part(255)]; 3]
    };
    let counts = [out[0][3], out[3][3], out[6][3]].map(|alpha| u32::from(alpha).div_ceil(64));
    assert_eq!(counts, [1, 4, 1]);
    assert_eq!(out, counts.map(row).concat());
}

#[test]
fn minified_fills_keep_rows_opacity_and_custom_blending() {
    let img = image(16, 128, |x, y| [x as u8 * 8, y as u8, 90]);
    let mut paint = image_paint();
    let whole = draw(&img, (2, 16), &paint, Fill, None);
    let band = draw(&img, (2, 16), &paint, Fill, Some((6, 10)));
    assert_eq!(whole.data()[6 * 8..10 * 8], band.data()[6 * 8..10 * 8]);

    paint.blend_mode = BlendMode::LinearDodge;
    let blended = draw(&img, (2, 16), &paint, Fill, None);
    for (a, b) in whole.data().iter().zip(blended.data()) {
        assert!(a.abs_diff(*b) <= 1, "{a} {b}");
    }

    paint.blend_mode = BlendMode::Normal;
    paint.opacity = 0.5;
    let faint = draw(&img, (2, 16), &paint, Fill, None);
    assert!(
        faint
            .pixels()
            .iter()
            .all(|px| (127..=128).contains(&px.alpha()))
    );
}
