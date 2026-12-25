//! Image fills against the Rust rule: one texel of one level per sample.

use akort_design::ir::{BlendMode, ImageScaleMode, Transform2D};
use akort_design::raster::display_list::{
    DisplayList, PaintCmd, PathData, PathFillRule, ResolvedPaint, RoundedOutline,
};
use akort_design::raster::exact::image_levels::{
    ImageLevels, ImagePlacement, ImageSampling, ImageSpace, LevelBuilder, premultiplied, stored,
};
use akort_design::raster::exact::{FigmaRounding, SAMPLE_OFFSETS_SIXTEENTHS, over, store};
use akort_design::raster::gpu::ForcedSlices;
use kurbo::Affine;

use super::harness::{Canvas, Gpu, MODES, Picture, View, four_passes, list, rect_path, unit};
use super::translucent::assert_whole_and_sliced;

/// More than one tile of slices along both axes.
const SIZE: [u32; 2] = [300, 280];
const BACKGROUND: [u8; 4] = [250, 240, 230, 255];

/// One image fill that covers at least all of the view.
struct Case {
    name: &'static str,
    picture: Picture,
    mode: ImageScaleMode,
    crop: Option<Transform2D>,
    scale: f32,
    node_size: [f32; 2],
    transform: Transform2D,
    level: u32,
}

fn case(name: &'static str, picture: Picture, node_size: [f32; 2], level: u32) -> Case {
    Case {
        name,
        picture,
        mode: ImageScaleMode::Fill,
        crop: None,
        scale: 1.0,
        node_size,
        transform: Transform2D::identity(),
        level,
    }
}

fn placed([m00, m10, m01, m11]: [f32; 4], [m02, m12]: [f32; 2]) -> Transform2D {
    Transform2D {
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    }
}

fn turned(degrees: f32, corner: [f32; 2]) -> Transform2D {
    let (sin, cos) = degrees.to_radians().sin_cos();
    placed([cos, sin, -sin, cos], corner)
}

fn cases() -> Vec<Case> {
    use Picture::{Large, Small};
    let whole = SIZE.map(|side| side as f32);
    let upright = [1.0, 0.0, 0.0, 1.0];
    vec![
        case("enlarged", Small, whole, 0),
        case("reduced within the image", Large, [900.0, 860.0], 0),
        case("reduced once", Large, [420.0, 400.0], 1),
        case("reduced twice", Large, whole, 2),
        Case {
            transform: placed(upright, [-0.3, -7.7]),
            ..case("between two texels", Large, [340.0, 330.0], 1)
        },
        Case {
            transform: placed([-1.0, 0.0, 0.0, 1.0], [300.0, 0.0]),
            ..case("mirrored", Small, whole, 0)
        },
        Case {
            mode: ImageScaleMode::Fit,
            ..case("letterboxed", Small, whole, 0)
        },
        Case {
            mode: ImageScaleMode::Tile,
            scale: 0.16,
            ..case("tiled", Small, whole, 0)
        },
        Case {
            mode: ImageScaleMode::Tile,
            scale: 0.73,
            transform: placed(upright, [-13.4, -20.9]),
            ..case("tiled from outside", Small, [330.0, 310.0], 0)
        },
        Case {
            mode: ImageScaleMode::Crop,
            crop: Some(placed([0.37, 0.0, 0.0, 0.41], [0.2, 0.55])),
            ..case("cropped", Large, whole, 0)
        },
        Case {
            mode: ImageScaleMode::Crop,
            crop: Some(placed([1.4, 0.0, 0.0, 1.2], [-0.2, -0.1])),
            ..case("cropped beyond the edges", Large, whole, 2)
        },
        Case {
            transform: turned(17.0, [25.0, -130.0]),
            ..case("rotated", Large, [420.0, 420.0], 1)
        },
        Case {
            mode: ImageScaleMode::Tile,
            scale: 0.31,
            transform: turned(-31.0, [-150.0, 70.0]),
            ..case("rotated tiles", Small, [450.0, 450.0], 0)
        },
    ]
}

impl Case {
    fn recorded(&self, opacity: f32) -> DisplayList {
        self.listed(opacity, false)
    }

    fn listed(&self, opacity: f32, is_direct: bool) -> DisplayList {
        let [width, height] = self.node_size;
        list(|b| {
            let path = rect_path(b, [0.0, 0.0, width, height]);
            let command = PaintCmd::FillPath {
                path,
                fill_rule: PathFillRule::NonZero,
                transform: self.transform,
                node_size: self.node_size,
                paint: ResolvedPaint::Image {
                    asset_hash: self.picture.name().to_owned(),
                    node_id: self.name.to_owned(),
                    scale_mode: self.mode,
                    image_transform: self.crop,
                    scaling_factor: self.scale,
                    filters: None,
                    is_video_poster: false,
                    is_direct,
                },
                blend_mode: BlendMode::Normal,
                opacity,
            };
            b.push_cmd(command).unwrap();
        })
    }

    fn space(&self, canvas: Canvas) -> ImageSpace {
        self.sampled(canvas, ImageSampling::Nearest)
    }

    fn sampled(&self, canvas: Canvas, sampling: ImageSampling) -> ImageSpace {
        let affine =
            |t: Transform2D| Affine::new([t.m00, t.m10, t.m01, t.m11, t.m02, t.m12].map(f64::from));
        let placement = match self.mode {
            ImageScaleMode::Fill => ImagePlacement::Fill,
            ImageScaleMode::Fit => ImagePlacement::Fit,
            ImageScaleMode::Crop => ImagePlacement::Crop(affine(self.crop.unwrap())),
            ImageScaleMode::Tile => ImagePlacement::Tile(self.scale),
        };
        let texels = match canvas {
            Canvas::Double => 2.0,
            Canvas::Single => 1.0,
        };
        let to_canvas = Affine::scale(texels) * affine(self.transform);
        let levels = ImageLevels::new(self.picture.size()).unwrap();
        let sampling = (sampling, [0; 2]);
        ImageSpace::sampled(to_canvas, self.node_size, levels, placement, sampling).unwrap()
    }
}

/// The premultiplied texels of a level.
fn level_of(picture: Picture, level: u32) -> Vec<[u8; 4]> {
    let [width, height] = picture.size();
    let levels = ImageLevels::new([width, height]).unwrap();
    let mut builder = LevelBuilder::new(levels, level).unwrap();
    let mut texels = Vec::new();
    for y in 0..height {
        let row: Vec<u8> = (0..width).flat_map(|x| picture.straight([x, y])).collect();
        let mut keep = |row: &[u8]| {
            texels.extend(row.as_chunks::<4>().0.iter().copied().map(premultiplied));
            Ok(())
        };
        builder.push_row(&row, &mut keep).unwrap();
    }
    texels
}

#[test]
fn every_sample_reads_the_texel_of_the_rust_rule() {
    let Some(mut gpu) = Gpu::open("every_sample_reads_the_texel_of_the_rust_rule") else {
        return;
    };
    for case in cases() {
        for (canvas, opacity) in [(Canvas::Double, 0.62), (Canvas::Single, 1.0)] {
            let view = View {
                size: SIZE,
                canvas,
                background: Some(unit(BACKGROUND)),
                rounding: MODES[0],
            };
            let space = case.space(canvas);
            if canvas == Canvas::Double {
                assert_eq!(space.level, case.level, "{}", case.name);
            }
            let texels = level_of(case.picture, space.level);
            // `four_passes` counts 1/32 output pixels.
            let sixteenth = match canvas {
                Canvas::Double => 1,
                Canvas::Single => 2,
            };
            let expected = four_passes(view, |at| {
                let at = at.map(|v| v / sixteenth);
                let offset = at.map(|v| (v % 16) as u8);
                let mut offsets = SAMPLE_OFFSETS_SIXTEENTHS.iter();
                let pass = offsets.position(|&known| known == offset).unwrap();
                match space.texel(at.map(|v| (v / 16) as i32), pass) {
                    Some([x, y]) => {
                        let texel = texels[(y * space.size[0] + x) as usize];
                        over(stored(texel, opacity), BACKGROUND)
                    }
                    None => BACKGROUND,
                }
            });
            let dl = case.recorded(opacity);
            let what = format!("{} on {canvas:?} at {opacity}", case.name);
            assert_whole_and_sliced(&mut gpu, &what, &dl, view, &expected);
        }
    }
}

#[test]
fn a_filtered_rect_takes_colour_and_coverage_once_per_pass_and_pixel() {
    let test = "a_filtered_rect_takes_colour_and_coverage_once_per_pass_and_pixel";
    let Some(mut gpu) = Gpu::open(test) else {
        return;
    };
    // Whole steps of the 1/256 grid, on which the edges stay where they are.
    let corner = [5.296_875, 4.351_562_5];
    let node_size = [36.5, 30.125];
    let upright = [1.0, 0.0, 0.0, 1.0];
    let beside_the_grid = |picture| Case {
        transform: placed(upright, corner),
        ..case("filtered", picture, node_size, 0)
    };
    let tiled = Case {
        mode: ImageScaleMode::Tile,
        scale: 0.73,
        ..beside_the_grid(Picture::Small)
    };
    for (case, opacity) in [
        (beside_the_grid(Picture::Large), 1.0),
        (beside_the_grid(Picture::Small), 0.62),
        (tiled, 1.0),
    ] {
        let view = View {
            size: [48, 40],
            canvas: Canvas::Double,
            background: Some(unit(BACKGROUND)),
            rounding: FigmaRounding::Export,
        };
        let space = case.sampled(view.canvas, ImageSampling::Cubic { texels_per_px: 2 });
        let kernel = space.cubic.unwrap();
        let texels = level_of(case.picture, space.level);
        let expected = four_passes(view, |at| {
            let offset = at.map(|v| (v % 16) as u8);
            let mut offsets = SAMPLE_OFFSETS_SIXTEENTHS.iter();
            let pass = offsets.position(|&known| known == offset).unwrap();
            let texel = at.map(|v| (v / 16) as i32);
            let place = kernel.point(texel, pass).map(|v| v / 2.0);
            let is_inside = (0..2).all(|axis: usize| {
                let into = place[axis] - corner[axis];
                (0.0..node_size[axis]).contains(&into)
            });
            let load = |x: u32, y: u32| texels[(y * space.size[0] + x) as usize];
            match space.filtered(&kernel, (texel, pass), load) {
                Some(color) if is_inside => {
                    over(color.map(|channel| store(channel * opacity)), BACKGROUND)
                }
                _ => BACKGROUND,
            }
        });
        let mut dl = case.listed(opacity, true);
        dl.is_bicubic = true;
        let what = format!("{:?} at {opacity}", case.mode);
        for grid in [[1, 1], [2, 2]] {
            gpu.force_slices(ForcedSlices::Grid(grid));
            let (actual, _) = gpu.premultiplied_with_diagnostics(&dl, view);
            assert_eq!(actual.len(), expected.len(), "{what}");
            // The two sum up to 225 texels in another order, which can move a level by one.
            let is_near = |(a, b): (&[u8; 4], &[u8; 4])| (0..4).all(|i| a[i].abs_diff(b[i]) <= 1);
            let far = actual.iter().zip(&expected).position(|pair| !is_near(pair));
            assert_eq!(far, None, "{what}, slices {grid:?}");
        }
    }
}

#[test]
fn the_round_corners_of_a_picture_are_cubic() {
    let Some(mut gpu) = Gpu::open("the_round_corners_of_a_picture_are_cubic") else {
        return;
    };
    let side = 100.0;
    let circle = RoundedOutline {
        rect: [0.0, 0.0, side, side],
        radii: [side / 2.0; 4],
        radii_down: [side / 2.0; 4],
        has_cubic_corners: false,
        is_stroked: false,
    };
    let view = View {
        size: [100, 100],
        canvas: Canvas::Double,
        background: Some(unit(BACKGROUND)),
        rounding: FigmaRounding::Export,
    };
    let mut drawn = |paint: ResolvedPaint, rounded: Option<RoundedOutline>| {
        let dl = list(|b| {
            let path = PathData::from_tiny_skia_path(&circle.ellipse_path().unwrap());
            let command = PaintCmd::FillPath {
                path: b.push_rounded_path(path, rounded).unwrap(),
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                node_size: [side; 2],
                paint,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            };
            b.push_cmd(command).unwrap();
        });
        gpu.premultiplied(&dl, view)
    };
    let picture = || ResolvedPaint::Image {
        asset_hash: Picture::Small.name().to_owned(),
        node_id: "photo".to_owned(),
        scale_mode: ImageScaleMode::Fill,
        image_transform: None,
        scaling_factor: 1.0,
        filters: None,
        is_video_poster: false,
        is_direct: true,
    };
    let ink = || ResolvedPaint::Constant([0.0, 0.0, 0.0, 1.0]);
    assert!(drawn(picture(), Some(circle)) == drawn(picture(), None));
    // A circle and its cubics differ at some samples, so the first line does test something.
    assert!(drawn(ink(), Some(circle)) != drawn(ink(), None));
}
