//! Shapes on whole pixels, where 4x MSAA and the CPU's analytic coverage must agree.

use crate::limits::RequestMemoryBudget;
use crate::raster::coverage::Passes;
use crate::raster::paint::samples_nearest;
use std::io::Cursor;
use std::sync::Arc;

use tiny_skia::{PathBuilder, Pixmap};

use super::coverage::{stroke_area, stroke_radii};
use super::*;
use crate::ir::{
    BlurLook, BooleanOp, ColorRgba, FigmaRounding, ImageFilters, ImageScaleMode, StrokeCap,
    StrokeJoin,
};
use crate::limits::MAX_RENDER_EDGE;
use crate::raster::cpu::{CpuReplayParams, CpuTinySkiaBackend};
use crate::raster::display_list::{
    BooleanExpr, DisplayListBuilder, PackedGradientStop, PaintCmd, PathVerb, Placement,
};
use crate::raster::gpu::device::{GpuContext, TexturePool};
use crate::raster::gpu::images::GpuImageCache;
use crate::raster::gpu::pipelines::GpuPipelines;
use crate::raster::gpu::readback::{ensure_healthy, gpu_or_skip};
use crate::raster::gpu::replay::{
    GpuReplayResources, GpuReplayTarget, render_display_list_to_rgba_blocking,
};
use crate::raster::paint::color_to_skia;
use crate::raster::pattern_picture::PatternCell;
use crate::traits::AssetLookup;

use PathFillRule::{EvenOdd, NonZero};

pub(super) const MIB: usize = 1024 * 1024;
pub(super) const FRAME: [u32; 2] = [40, 24];
/// Rounding of 8-bit blending and of gradients; wrong coverage is off by far more.
const TOLERANCE: u8 = 3;
const BACKDROP: ColorRgba = rgba(0.2, 0.7, 0.9, 1.0);
const COLOR: ResolvedPaint = ResolvedPaint::Solid(rgba(0.9, 0.35, 0.1, 0.5));
const FULL: [f32; 4] = [0.0, 0.0, 40.0, 24.0];
/// Both contours wind the same way, so only the even-odd rule leaves a hole.
const RING: [[f32; 4]; 2] = [[4.0, 4.0, 32.0, 16.0], [10.0, 8.0, 12.0, 6.0]];
/// Winds to 0 modulo 256 on the `R16Float` route and on the chunked `Rg16Float` route.
pub(super) const HIGH_WINDINGS: [usize; 2] = [256, 1280];

pub(super) const fn rgba(r: f32, g: f32, b: f32, a: f32) -> ColorRgba {
    ColorRgba { r, g, b, a }
}

struct OneImage(Vec<u8>);

impl AssetLookup for OneImage {
    fn get_asset(&self, hash: &str) -> Option<&[u8]> {
        (hash == "asset").then_some(self.0.as_slice())
    }
}

/// Four by two opaque pixels of distinct colors.
fn png() -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::RgbaImage::from_fn(4, 2, |x, y| {
        image::Rgba([(x * 80) as u8, (y * 200) as u8, 90, 255])
    })
    .write_to(&mut out, image::ImageFormat::Png)
    .unwrap();
    out.into_inner()
}

pub(super) struct Gpu {
    pub(super) ctx: GpuContext,
    pub(super) pipes: GpuPipelines,
    pub(super) pool: TexturePool,
    pub(super) images: GpuImageCache,
}

impl Gpu {
    pub(super) fn open(test: &str) -> Option<Self> {
        let ctx = gpu_or_skip(test)?;
        Some(Self {
            pipes: GpuPipelines::new(&ctx.device),
            pool: TexturePool::new(&ctx),
            images: GpuImageCache::new(&ctx),
            ctx,
        })
    }
}

/// Asserts that both backends paint and diagnose `build` alike, and that it paints something.
pub(super) fn assert_parity(
    gpu: &mut Option<Gpu>,
    name: &str,
    build: impl FnOnce(&mut DisplayListBuilder),
) {
    let budget = RequestMemoryBudget::new(64 * MIB);
    let mut builder = DisplayListBuilder::new([0.0; 4], None, budget.clone()).unwrap();
    build(&mut builder);
    let dl = builder.finish();
    let assets = OneImage(png());

    // GPU runs 2x SSAA at eff_scale = 1.0, so compare against 2x supersampled CPU with the same
    // byte-domain 2x2 box downsample (`supersample.rs:448-460`).
    let mut cpu_2x = Pixmap::new(FRAME[0] * 2, FRAME[1] * 2).unwrap();
    cpu_2x.fill(color_to_skia(BACKDROP, 1.0));
    let blank_2x = cpu_2x.clone();
    let params = CpuReplayParams {
        viewport_ts: Transform::from_scale(2.0, 2.0),
        eff_scale: 2.0,
        passes: Passes::Mean,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let mut expected = Vec::new();
    CpuTinySkiaBackend::new(&assets, budget.clone())
        .replay_into_pixmap(&dl, &mut cpu_2x, params, &mut expected)
        .unwrap();
    assert!(
        cpu_2x.data() != blank_2x.data(),
        "{name}: the CPU painted nothing"
    );
    let mut cpu_down = vec![0_u8; (FRAME[0] * FRAME[1] * 4) as usize];
    let (w, h, w2) = (
        FRAME[0] as usize,
        FRAME[1] as usize,
        (FRAME[0] * 2) as usize,
    );
    let src = cpu_2x.data();
    for y in 0..h {
        for x in 0..w {
            let mut sum = [2_u32; 4];
            for dy in 0..2 {
                for dx in 0..2 {
                    let i = ((y * 2 + dy) * w2 + (x * 2 + dx)) * 4;
                    for c in 0..4 {
                        sum[c] += u32::from(src[i + c]);
                    }
                }
            }
            let a = (sum[3] >> 2).min(255) as u8;
            let o = (y * w + x) * 4;
            cpu_down[o] = ((sum[0] >> 2).min(u32::from(a))) as u8;
            cpu_down[o + 1] = ((sum[1] >> 2).min(u32::from(a))) as u8;
            cpu_down[o + 2] = ((sum[2] >> 2).min(u32::from(a))) as u8;
            cpu_down[o + 3] = a;
        }
    }

    let Some(gpu) = gpu else { return };
    let resources = GpuReplayResources {
        ctx: &gpu.ctx,
        pipes: &gpu.pipes,
        pool: &mut gpu.pool,
        images: &mut gpu.images,
        assets: &assets,
        budget: &budget,
    };
    let target = GpuReplayTarget {
        viewport_ts: Transform2D::identity(),
        eff_scale: 1.0,
        target_size: FRAME,
        background: Some(BACKDROP),
        rounding: FigmaRounding::DEFAULT,
        look: BlurLook::DEFAULT,
    };
    let mut found = Vec::new();
    let (pixels, _res) =
        render_display_list_to_rgba_blocking(resources, &dl, target, &mut found).unwrap();
    ensure_healthy(&gpu.ctx).unwrap();
    assert_eq!(found, expected, "{name}");
    // The backdrop is opaque, so straight and premultiplied bytes are the same.
    let differences = pixels.iter().zip(&cpu_down).map(|(a, b)| a.abs_diff(*b));
    let worst = differences.max().unwrap();
    assert!(worst <= TOLERANCE, "{name}: off by {worst}");
}

fn translation(x: f32, y: f32) -> Transform2D {
    let mut ts = Transform2D::identity();
    (ts.m02, ts.m12) = (x, y);
    ts
}

pub(super) fn push_rects<'r>(
    b: &mut DisplayListBuilder,
    rects: impl IntoIterator<Item = &'r [f32; 4]>,
) -> PathId {
    let mut path = PathBuilder::new();
    for &[x, y, w, h] in rects {
        path.push_rect(Rect::from_xywh(x, y, w, h).unwrap());
    }
    b.push_tiny_skia_path(&path.finish().unwrap()).unwrap()
}

fn push(b: &mut DisplayListBuilder, commands: impl IntoIterator<Item = PaintCmd>) {
    for cmd in commands {
        b.push_cmd(cmd).unwrap();
    }
}

fn fill(path: PathId, fill_rule: PathFillRule, blend_mode: BlendMode) -> PaintCmd {
    PaintCmd::FillPath {
        path,
        fill_rule,
        transform: Transform2D::identity(),
        node_size: [40.0, 24.0],
        paint: COLOR,
        blend_mode,
        opacity: 0.8,
    }
}

fn clip(path: PathId, fill_rule: PathFillRule, inverted: bool) -> PaintCmd {
    PaintCmd::PushClip {
        path,
        fill_rule,
        transform: Transform2D::identity(),
        inverted,
    }
}

fn stroke_spec(weight: f32, align: StrokeAlign) -> StrokeSpec {
    StrokeSpec {
        weight,
        align,
        cap: StrokeCap::None,
        join: StrokeJoin::Miter,
        miter_limit: 4.0,
        dash_pattern: Vec::new(),
        dash_offset: 0.0,
        ring: None,
        open_shape: false,
        svg_hairline_compat: false,
    }
}

#[test]
fn fills_and_clips_follow_their_own_fill_rule() {
    let gpu = &mut Gpu::open("fills_and_clips_follow_their_own_fill_rule");
    for rule in [NonZero, EvenOdd] {
        for blend in [
            BlendMode::Normal,
            BlendMode::Multiply,
            BlendMode::LinearBurn,
        ] {
            assert_parity(gpu, &format!("{rule:?} {blend:?} fill"), |b| {
                let ring = push_rects(b, &RING);
                push(b, [fill(ring, rule, blend)]);
            });
            for inverted in [false, true] {
                let name = format!("{blend:?} under a {rule:?} clip, inverted {inverted}");
                assert_parity(gpu, &name, |b| {
                    let (ring, full) = (push_rects(b, &RING), push_rects(b, [&FULL]));
                    let left = push_rects(b, [&[0.0, 0.0, 30.0, 24.0]]);
                    // The last fill needs a rebuild, because a marked clip was popped before it.
                    let commands = [
                        clip(left, NonZero, false),
                        clip(ring, rule, inverted),
                        fill(full, NonZero, blend),
                        PaintCmd::PopClip,
                        fill(ring, EvenOdd, blend),
                        PaintCmd::PopClip,
                        fill(ring, NonZero, BlendMode::Normal),
                    ];
                    push(b, commands);
                });
            }
        }
    }
}

#[test]
fn windings_that_wrap_the_stencil_stay_filled() {
    let gpu = &mut Gpu::open("windings_that_wrap_the_stencil_stay_filled");
    for copies in HIGH_WINDINGS {
        let stack = |b: &mut DisplayListBuilder| push_rects(b, vec![&RING[1]; copies]);
        for blend in [BlendMode::Normal, BlendMode::Screen] {
            assert_parity(gpu, &format!("{copies} windings {blend:?}"), |b| {
                let path = stack(b);
                push(b, [fill(path, NonZero, blend)]);
            });
            for inverted in [false, true] {
                let name = format!("{copies} winding clip {blend:?}, inverted {inverted}");
                assert_parity(gpu, &name, |b| {
                    let (path, full) = (stack(b), push_rects(b, [&FULL]));
                    let clip = clip(path, NonZero, inverted);
                    push(b, [clip, fill(full, NonZero, blend), PaintCmd::PopClip]);
                });
            }
        }
        assert_parity(gpu, &format!("{copies} winding Boolean leaf"), |b| {
            let (path, outer) = (stack(b), push_rects(b, [&RING[0]]));
            push_boolean_fill(b, BooleanOp::Subtract, &[outer, path], BlendMode::Normal);
        });
    }
}

#[test]
fn scissored_high_winding_fills_and_clips_match_cpu() {
    let gpu = &mut Gpu::open("scissored_high_winding_fills_and_clips_match_cpu");
    let window = [6.0, 6.0, 20.0, 12.0];
    for copies in HIGH_WINDINGS {
        assert_parity(gpu, &format!("scissored {copies} winding fill"), |b| {
            let scissor = push_rects(b, [&window]);
            let stack = push_rects(b, vec![&RING[0]; copies]);
            push(
                b,
                [
                    clip(scissor, NonZero, false),
                    fill(stack, NonZero, BlendMode::Normal),
                    PaintCmd::PopClip,
                ],
            );
        });
        for inverted in [false, true] {
            let name = format!("scissored {copies} winding clip, inverted {inverted}");
            assert_parity(gpu, &name, |b| {
                let scissor = push_rects(b, [&window]);
                let stack = push_rects(b, vec![&RING[1]; copies]);
                let full = push_rects(b, [&FULL]);
                push(
                    b,
                    [
                        clip(scissor, NonZero, false),
                        clip(stack, NonZero, inverted),
                        fill(full, NonZero, BlendMode::Normal),
                        PaintCmd::PopClip,
                        PaintCmd::PopClip,
                    ],
                );
            });
        }
    }
}

pub(super) fn push_boolean(
    b: &mut DisplayListBuilder,
    op: BooleanOp,
    paths: &[PathId],
) -> BooleanId {
    let leaf = |path: &PathId| BooleanExpr::Leaf {
        path: *path,
        fill_rule: NonZero,
        transform: Transform2D::identity(),
    };
    let children = paths.iter().map(leaf).collect();
    b.push_boolean(BooleanExpr::Combine { op, children })
        .unwrap()
}

fn push_boolean_fill(
    b: &mut DisplayListBuilder,
    op: BooleanOp,
    paths: &[PathId],
    blend_mode: BlendMode,
) {
    let bool_id = push_boolean(b, op, paths);
    let fill = PaintCmd::FillBoolean {
        bool_id,
        transform: Transform2D::identity(),
        node_size: [40.0, 24.0],
        paint: COLOR,
        blend_mode,
        opacity: 1.0,
    };
    push(b, [fill]);
}

#[test]
fn booleans_fold_in_order_and_are_clipped_only_when_painted() {
    use BooleanOp::{Exclude, Intersect, Subtract, Union};
    let gpu = &mut Gpu::open("booleans_fold_in_order_and_are_clipped_only_when_painted");
    let shapes = [
        [0.0, 4.0, 28.0, 16.0],
        [10.0, 8.0, 24.0, 8.0],
        [16.0, 2.0, 6.0, 20.0],
    ];
    for op in [Union, Subtract, Intersect, Exclude] {
        for blend in [BlendMode::Normal, BlendMode::Difference] {
            assert_parity(gpu, &format!("{op:?} {blend:?}"), |b| {
                let paths = shapes.map(|shape| push_rects(b, [&shape]));
                let left = push_rects(b, [&[0.0, 0.0, 25.0, 24.0]]);
                push(b, [clip(left, NonZero, false)]);
                push_boolean_fill(b, op, &paths, blend);
                push(b, [PaintCmd::PopClip]);
            });
        }
        assert_parity(gpu, &format!("{op:?} with an operand off the frame"), |b| {
            let paths = [shapes[0], [90.0, 90.0, 5.0, 5.0]].map(|shape| push_rects(b, [&shape]));
            let marker = push_rects(b, [&shapes[2]]);
            push(b, [fill(marker, NonZero, BlendMode::Normal)]);
            push_boolean_fill(b, op, &paths, BlendMode::Normal);
        });
    }
    for align in [
        StrokeAlign::Inside,
        StrokeAlign::Center,
        StrokeAlign::Outside,
    ] {
        // The shape touches the left frame edge, where the CPU strokes it as well.
        assert_parity(gpu, &format!("{align:?} Boolean stroke"), |b| {
            let paths = shapes.map(|shape| push_rects(b, [&shape]));
            let stroke = PaintCmd::StrokeBoolean {
                bool_id: push_boolean(b, Subtract, &paths[..2]),
                transform: Transform2D::identity(),
                node_size: [40.0, 24.0],
                weight: 3.0,
                align,
                paint: COLOR,
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            };
            push(b, [stroke]);
        });
    }
}

#[test]
fn aligned_strokes_are_clipped_to_their_base_path() {
    let gpu = &mut Gpu::open("aligned_strokes_are_clipped_to_their_base_path");
    for align in [
        StrokeAlign::Inside,
        StrokeAlign::Center,
        StrokeAlign::Outside,
    ] {
        for blend_mode in [BlendMode::Normal, BlendMode::Multiply] {
            assert_parity(gpu, &format!("{align:?} {blend_mode:?} stroke"), |b| {
                let path = push_rects(b, [&[8.0, 6.0, 20.0, 12.0]]);
                let stroke = PaintCmd::StrokePath {
                    path,
                    fill_rule: NonZero,
                    transform: translation(2.0, -1.0),
                    node_size: [20.0, 12.0],
                    stroke: stroke_spec(2.0, align),
                    paint: COLOR,
                    blend_mode,
                    opacity: 1.0,
                };
                push(b, [stroke]);
            });
        }
    }
}

#[test]
fn gradients_images_and_icons_match_the_cpu() {
    let gpu = &mut Gpu::open("gradients_images_and_icons_match_the_cpu");
    let paint_node =
        |gpu: &mut Option<Gpu>,
         name: &str,
         paint: &dyn Fn(&mut DisplayListBuilder) -> ResolvedPaint| {
            assert_parity(gpu, name, |b| {
                let node = [0.0, 0.0, 16.0, 16.0];
                let (path, paint) = (push_rects(b, [&node]), paint(b));
                let fill = PaintCmd::FillPath {
                    path,
                    fill_rule: NonZero,
                    transform: translation(5.0, 3.0),
                    node_size: [16.0, 16.0],
                    paint,
                    blend_mode: BlendMode::Normal,
                    opacity: 0.75,
                };
                push(b, [fill]);
            });
        };

    let stops = |b: &mut DisplayListBuilder| {
        let colors = [
            (0.1, rgba(1.0, 0.0, 0.2, 1.0)),
            (0.9, rgba(0.0, 0.6, 1.0, 0.5)),
        ];
        let stops = colors.map(|(position, color)| PackedGradientStop { position, color });
        b.push_stops(stops.to_vec()).unwrap()
    };
    let transform = Transform2D::identity();
    paint_node(gpu, "linear", &|b| ResolvedPaint::LinearGradient {
        stops: stops(b),
        transform,
    });
    paint_node(gpu, "radial", &|b| ResolvedPaint::RadialGradient {
        stops: stops(b),
        transform,
    });
    paint_node(gpu, "diamond", &|b| ResolvedPaint::DiamondGradient {
        stops: stops(b),
        transform,
    });

    let mut half = Transform2D::identity();
    (half.m00, half.m11) = (0.5, 0.5);
    let filters = ImageFilters {
        contrast: 0.3,
        saturation: -0.4,
        ..ImageFilters::default()
    };
    // Cells of 7 x 5 units with a gap, and some that begin inside a texel.
    for (size, start) in [([7.0, 5.0], [0.0; 2]), ([6.3, 5.7], [-2.25, 3.5])] {
        let budget = RequestMemoryBudget::new(8 << 20);
        let mut inner = DisplayListBuilder::new([0.0, 0.0, 7.0, 5.0], None, budget).unwrap();
        let path = push_rects(&mut inner, [&[0.0, 0.0, 5.0, 3.5]]);
        let source = PaintCmd::FillPath {
            path,
            fill_rule: NonZero,
            transform: Transform2D::identity(),
            node_size: [5.0, 3.5],
            paint: COLOR,
            blend_mode: BlendMode::Normal,
            opacity: 0.8,
        };
        push(&mut inner, [source]);
        let cell = PatternCell::new(inner.finish(), size, 3.5, "n1".to_owned());
        let cell = Arc::new(cell);
        paint_node(gpu, &format!("pattern from {start:?}"), &|_| {
            let cell = Arc::clone(&cell);
            ResolvedPaint::Pattern { cell, start }
        });
    }

    // Letterboxing leaves whole rows empty, because the image is twice as wide as high.
    for (scale_mode, image_transform, filters) in [
        (ImageScaleMode::Fill, None, None),
        (ImageScaleMode::Fill, None, Some(filters)),
        (ImageScaleMode::Fit, None, None),
        (ImageScaleMode::Tile, None, None),
        (ImageScaleMode::Crop, Some(half), None),
    ] {
        for is_video_poster in [false, true] {
            let name = format!("{scale_mode:?} image, video {is_video_poster}");
            paint_node(gpu, &name, &|_| ResolvedPaint::Image {
                is_direct: false,
                asset_hash: "asset".to_owned(),
                node_id: "n1".to_owned(),
                scale_mode,
                image_transform,
                scaling_factor: 1.0,
                turns: Default::default(),
                filters,
                is_video_poster,
            });
        }
    }

    assert_parity(gpu, "missing image next to an icon", |b| {
        let path = push_rects(b, [&RING[0]]);
        let missing = PaintCmd::FillPath {
            path,
            fill_rule: NonZero,
            transform: Transform2D::identity(),
            node_size: [40.0, 24.0],
            paint: ResolvedPaint::Image {
                asset_hash: "absent".to_owned(),
                node_id: "n2".to_owned(),
                scale_mode: ImageScaleMode::Fill,
                image_transform: None,
                scaling_factor: 1.0,
                turns: Default::default(),
                filters: None,
                is_video_poster: false,
                is_direct: false,
            },
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        };
        let icon = PaintCmd::DrawSvgIcon {
            tinted_svg: concat!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">"#,
                r##"<rect x="2" y="2" width="4" height="4" fill="#d03050"/></svg>"##
            )
            .to_owned(),
            transform: translation(6.0, 4.0),
            svg_size: [8.0, 8.0],
            node_size: [16.0, 16.0],
        };
        push(b, [missing, icon]);
    });
}

#[test]
fn inline_images_are_read_nearest_when_they_grow() {
    for (scale, nearest) in [
        ((1.0, 1.0), true),
        ((2.0, 3.0), true),
        ((2.0, 0.5), false),
        ((0.5, 0.5), false),
    ] {
        let ts = Transform::from_row(scale.0, 0.0, 0.0, scale.1, 0.5, 7.0);
        assert_eq!(samples_nearest(ts), nearest, "{scale:?}");
    }
}

#[test]
fn boolean_strokes_round_and_pad_like_the_cpu() {
    let radii = |weight, align| stroke_radii(BooleanStroke { weight, align }, 2.0, [40, 24]);
    assert_eq!(radii(1.5, StrokeAlign::Inside), [0, 3]);
    assert_eq!(radii(0.1, StrokeAlign::Outside), [1, 0]);
    assert_eq!(radii(1.5, StrokeAlign::Center), [2, 1]);
    assert_eq!(radii(0.1, StrokeAlign::Center), [1, 0]);
    assert_eq!(radii(1e9, StrokeAlign::Inside), [0, 40]);

    let rect = |min, max| PixelRect { min, max };
    let inner = rect([10, 10], [20, 20]);
    let frame = rect([0, 0], [40, 24]);
    assert_eq!(stroke_area(inner, 3, frame), rect([7, 7], [23, 23]));
    let bleeding = rect([0, 2], [40, 24]);
    assert_eq!(stroke_area(bleeding, 5, frame), rect([-1, -1], [41, 25]));
    // The canvas of a large picture has more pixels than any surface of the CPU, and still its border.
    let large = rect([0, 0], [11_520, 8_560]);
    assert_eq!(
        stroke_area(large, 2, large),
        rect([-1, -1], [11_521, 8_561])
    );
    let edge = MAX_RENDER_EDGE as i32;
    let longest = rect([0, 0], [edge, 100]);
    assert_eq!(stroke_area(longest, 2, longest), rect([0, -1], [edge, 101]));
    // A cropped frame begins inside of what it would be, where nothing ends.
    let uncropped = rect([-30, -500], [40, 24]);
    let shape = rect([-30, -500], [4, 4]);
    assert_eq!(stroke_area(shape, 5, uncropped), rect([-31, -501], [9, 9]));

    let frame = rect([0, 0], [100, 70]);
    let snapped = rect([65, 3], [90, 66]).snapped_within(frame);
    assert_eq!(snapped, rect([64, 0], [100, 70]));
}

#[test]
fn hairlines_become_one_faded_pixel() {
    let identity = Transform::identity();
    assert_eq!(hairline_coverage(0.0, identity), Some(1.0));
    assert_eq!(hairline_coverage(0.5, identity), Some(0.5));
    assert_eq!(hairline_coverage(1.5, identity), None);
    assert_eq!(hairline_coverage(-1.0, identity), None);
    assert_eq!(hairline_coverage(f32::NAN, identity), None);

    let points = vec![[2.0, 4.0], [10.0, 4.0]];
    let line = PathData {
        verbs: vec![PathVerb::MoveTo, PathVerb::LineTo],
        bounds: PathData::compute_bounds(&points),
        points,
        placement: Placement::Grid,
    };
    let budget = RequestMemoryBudget::new(MIB);
    let mut spec = stroke_spec(0.0, StrokeAlign::Center);
    let bounds = |spec: &StrokeSpec| {
        let double = Transform::from_scale(2.0, 2.0);
        let outline = hairline_outline(&line, spec, double, &budget).unwrap();
        outline.map(|(outline, _res)| outline.bounds)
    };
    assert_eq!(bounds(&spec), Some([4.0, 7.5, 20.0, 8.5]));
    spec.svg_hairline_compat = true;
    // The first dash of an icon is 3 local units long and the rest of the line is a gap.
    spec.dash_pattern = vec![3.0, 50.0];
    assert_eq!(bounds(&spec), Some([4.0, 7.5, 10.0, 8.5]));
}
