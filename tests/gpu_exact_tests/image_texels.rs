//! Image fills against the Rust rule: one texel of one level per sample.

use akort_design::ir::{BlendMode, ImageScaleMode, Transform2D};
use akort_design::raster::display_list::{DisplayList, PaintCmd, PathFillRule, ResolvedPaint};
use akort_design::raster::exact::image_levels::{
    ImageLevels, ImagePlacement, ImageSpace, LevelBuilder, premultiplied, stored,
};
use akort_design::raster::exact::{SAMPLE_OFFSETS_SIXTEENTHS, over};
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
                },
                blend_mode: BlendMode::Normal,
                opacity,
            };
            b.push_cmd(command).unwrap();
        })
    }

    fn space(&self, canvas: Canvas) -> ImageSpace {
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
        ImageSpace::new(to_canvas, self.node_size, levels, placement).unwrap()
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
        for (canvas, opacity) in [
            (Canvas::Double, 1.0),
            (Canvas::Double, 0.62),
            (Canvas::Single, 1.0),
        ] {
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
