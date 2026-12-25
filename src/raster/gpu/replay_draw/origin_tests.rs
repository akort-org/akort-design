//! A frame that starts anywhere on the canvas shows the bytes of the frame that shows all of it.

use std::io::Cursor;

use tiny_skia::PathBuilder;

use super::super::final_resolve::resolve_root;
use super::tests::{Gpu, MIB, push_rects, rgba};
use super::*;
use crate::ir::{
    BooleanOp, ColorRgba, FigmaRounding, ImageScaleMode, MaskKind, StrokeCap, StrokeJoin,
};
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{
    BooleanExpr, DisplayListBuilder, EffectSource, InlineImage, PackedGradientStop, PaintCmd,
    StopRange,
};
use crate::raster::gpu::readback::{ensure_healthy, readback_texture_rgba_blocking};
use crate::raster::gpu::replay::replay_commands;
use crate::raster::gpu::replay_state::GpuReplayInputs;
use crate::traits::AssetLookup;

use PathFillRule::NonZero;

const CANVAS: [u32; 2] = [1280, 1240];
const SLICE: [u32; 2] = [230, 190];
/// Multiples of 512 texels, where slices start, and corners that lie on no grid.
const ORIGINS: [[i32; 2]; 6] = [
    [512, 512],
    [1024, 512],
    [512, 1024],
    [701, 839],
    [513, 1021],
    [447, 459],
];
/// In scene units; the viewport doubles them.
const NODE: [f32; 2] = [303.7, 291.3];
const INK: ColorRgba = rgba(0.9, 0.35, 0.1, 0.7);

const ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><path d="M1 2 L23 5 L12 22 Z" fill="#c03060"/></svg>"##;

struct Photo(Vec<u8>);

impl Photo {
    /// Neighbouring texels differ in every channel.
    fn new() -> Self {
        let mut out = Cursor::new(Vec::new());
        image::RgbaImage::from_fn(61, 43, |x, y| {
            let channel = |a: u32, b: u32| ((x * a + y * b) % 256) as u8;
            image::Rgba([channel(83, 131), channel(151, 59), channel(37, 197), 255])
        })
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
        Self(out.into_inner())
    }
}

impl AssetLookup for Photo {
    fn get_asset(&self, hash: &str) -> Option<&[u8]> {
        (hash == "photo").then_some(self.0.as_slice())
    }
}

fn affine([m00, m01, m02, m10, m11, m12]: [f32; 6]) -> Transform2D {
    Transform2D {
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    }
}

/// Every node covers the middle of the canvas; its edges cross some of the slices.
fn nodes() -> [(&'static str, Transform2D); 5] {
    let (sin, cos) = 0.61_f32.sin_cos();
    [
        ("upright", affine([1.0, 0.0, 2235.613, 0.0, 1.0, -737.271])),
        ("scaled", affine([1.17, 0.0, 2231.07, 0.0, 0.93, -741.9])),
        ("flipped", affine([-1.0, 0.0, 2541.4, 0.0, 1.0, -737.271])),
        ("rotated", affine([cos, -sin, 2333.3, sin, cos, -811.1])),
        (
            "rotated and scaled",
            affine([1.3 * cos, -0.8 * sin, 2310.77, 1.3 * sin, 0.8 * cos, -821.3]),
        ),
    ]
}

fn builder() -> DisplayListBuilder {
    DisplayListBuilder::new([0.0; 4], None, RequestMemoryBudget::new(64 * MIB)).unwrap()
}

fn list(build: impl FnOnce(&mut DisplayListBuilder)) -> DisplayList {
    let mut builder = builder();
    build(&mut builder);
    builder.finish()
}

/// Premultiplied pixels of a frame of `size` that starts at `origin` of the canvas.
fn render(gpu: &mut Gpu, dl: &DisplayList, origin: [i32; 2], size: [u32; 2]) -> Vec<[u8; 4]> {
    let (budget, mut found) = (RequestMemoryBudget::new(256 * MIB), Vec::new());
    let photo = Photo::new();
    let mut session = GpuReplaySession::new(GpuReplayInputs {
        ctx: &gpu.ctx,
        pipes: &gpu.pipes,
        vram: gpu.ctx.vram_budget(),
        pool: &mut gpu.pool,
        images: &mut gpu.images,
        assets: &photo,
        budget: &budget,
        diagnostics: &mut found,
        viewport_ts: affine([2.0, 0.0, -4003.37, 0.0, 2.0, 1941.83]),
        eff_scale: 2.0,
        target_size: CANVAS,
        rounding: FigmaRounding::DEFAULT,
    })
    .unwrap();
    let clear = wgpu::Color::TRANSPARENT;
    session.push_target_frame(size, origin, clear).unwrap();
    replay_commands(&mut session, dl).unwrap();
    let frame = session.pop_target_frame().unwrap();
    let resolved = resolve_root(&mut session, frame, size, FigmaRounding::DEFAULT).unwrap();
    session.finish().unwrap();
    assert!(found.is_empty(), "{found:?}");
    let texture = resolved.texture();
    let (ctx, [width, height]) = (&gpu.ctx, size);
    let vram = ctx.vram_budget();
    let read = readback_texture_rgba_blocking(ctx, vram, &budget, texture, width, height, None);
    let (pixels, _reservation) = read.unwrap();
    ensure_healthy(ctx).unwrap();
    pixels.as_chunks::<4>().0.to_vec()
}

/// `missed` pixels per slice may differ.
fn assert_every_slice_matches(gpu: &mut Gpu, what: &str, dl: &DisplayList, missed: usize) {
    let whole = render(gpu, dl, [0; 2], CANVAS);
    let mut painted = 0;
    for origin in ORIGINS {
        let slice = render(gpu, dl, origin, SLICE);
        painted += usize::from(slice.iter().any(|pixel| pixel[3] > 0));
        let [left, top] = origin.map(|v| v as usize);
        let [width, height] = SLICE.map(|v| v as usize);
        let rows = (top..top + height).map(|y| {
            let start = y * CANVAS[0] as usize + left;
            &whole[start..start + width]
        });
        let differs = rows.flatten().zip(&slice).filter(|(a, b)| a != b);
        let differs: Vec<_> = differs.collect();
        assert!(
            differs.len() <= missed,
            "{what}: {} pixels differ from {origin:?}, (whole, slice) {:?}",
            differs.len(),
            differs[0]
        );
        if !differs.is_empty() {
            eprintln!("{what}: {} pixels differ from {origin:?}", differs.len());
        }
    }
    assert!(painted >= 3, "{what}: only {painted} slices show it");
}

fn stops(b: &mut DisplayListBuilder) -> StopRange {
    let stops = (0..9).map(|index| PackedGradientStop {
        position: index as f32 / 8.0,
        color: match index % 3 {
            0 => rgba(1.0, 0.1, 0.0, 1.0),
            1 => rgba(0.0, 0.8, 1.0, 0.6),
            _ => rgba(1.0, 1.0, 0.3, 1.0),
        },
    });
    b.push_stops(stops.collect()).unwrap()
}

fn photo(scale_mode: ImageScaleMode, scaling_factor: f32) -> ResolvedPaint {
    ResolvedPaint::Image {
        asset_hash: "photo".to_owned(),
        node_id: "photo".to_owned(),
        scale_mode,
        image_transform: Some(affine([0.71, 0.13, 0.05, -0.09, 0.83, 0.11])),
        scaling_factor,
        turns: Default::default(),
        filters: None,
        is_video_poster: false,
        is_direct: false,
    }
}

fn paints(stops: StopRange) -> Vec<(&'static str, ResolvedPaint)> {
    let transform = affine([1.37, 0.61, -0.44, -0.52, 1.21, 0.19]);
    vec![
        ("solid", ResolvedPaint::Solid(INK)),
        ("linear", ResolvedPaint::LinearGradient { stops, transform }),
        ("radial", ResolvedPaint::RadialGradient { stops, transform }),
        (
            "angular",
            ResolvedPaint::AngularGradient { stops, transform },
        ),
        (
            "diamond",
            ResolvedPaint::DiamondGradient { stops, transform },
        ),
        ("fill image", photo(ImageScaleMode::Fill, 1.0)),
        ("fitted image", photo(ImageScaleMode::Fit, 1.0)),
        ("cropped image", photo(ImageScaleMode::Crop, 1.0)),
        ("tiled image", photo(ImageScaleMode::Tile, 0.37)),
    ]
}

/// An outline of curves that nearly fills its node.
fn oval(b: &mut DisplayListBuilder) -> PathId {
    let bounds = Rect::from_xywh(0.0, 0.0, NODE[0], NODE[1]).unwrap();
    b.push_tiny_skia_path(&PathBuilder::from_oval(bounds).unwrap())
        .unwrap()
}

fn fill(path: PathId, transform: Transform2D, paint: ResolvedPaint) -> PaintCmd {
    PaintCmd::FillPath {
        path,
        fill_rule: NonZero,
        transform,
        node_size: NODE,
        paint,
        blend_mode: BlendMode::Normal,
        opacity: 0.93,
    }
}

fn push(b: &mut DisplayListBuilder, commands: impl IntoIterator<Item = PaintCmd>) {
    for cmd in commands {
        b.push_cmd(cmd).unwrap();
    }
}

#[test]
fn every_paint_has_the_same_bytes_in_every_frame() {
    let Some(mut gpu) = Gpu::open("every_paint_has_the_same_bytes_in_every_frame") else {
        return;
    };
    for (node, transform) in nodes() {
        for index in 0..paints(StopRange { start: 0, len: 0 }).len() {
            let mut name = "";
            let dl = list(|b| {
                let (path, stops) = (oval(b), stops(b));
                let (kind, paint) = paints(stops).swap_remove(index);
                name = kind;
                push(b, [fill(path, transform, paint)]);
            });
            assert_every_slice_matches(&mut gpu, &format!("{name}, {node}"), &dl, 0);
        }
    }
}

fn stroke(path: PathId, transform: Transform2D, weight: f32, align: StrokeAlign) -> PaintCmd {
    PaintCmd::StrokePath {
        path,
        fill_rule: NonZero,
        transform,
        node_size: NODE,
        stroke: StrokeSpec {
            weight,
            align,
            cap: StrokeCap::None,
            join: StrokeJoin::Miter,
            miter_limit: 4.0,
            dash_pattern: vec![17.3, 9.1],
            dash_offset: 0.0,
            ring: None,
            open_shape: false,
            svg_hairline_compat: true,
        },
        paint: ResolvedPaint::Solid(INK),
        blend_mode: BlendMode::Normal,
        opacity: 1.0,
    }
}

fn shadow(source: EffectSource) -> [PaintCmd; 2] {
    let (color, blend_mode) = (rgba(0.1, 0.2, 0.6, 0.8), BlendMode::Normal);
    [
        PaintCmd::DropShadow {
            source,
            color,
            offset: [-21.3, 17.9],
            radius: 0.0,
            spread: 0.0,
            show_behind_node: false,
            blend_mode,
            is_layered: false,
        },
        PaintCmd::InnerShadow {
            source,
            color,
            offset: [33.7, 29.1],
            radius: 0.0,
            spread: 0.0,
            blend_mode,
        },
    ]
}

/// Everything that places an outline or an image in a way of its own; raster effects and Boolean strokes read past the frame.
fn scenes(
    b: &mut DisplayListBuilder,
    transform: Transform2D,
) -> Vec<(&'static str, Vec<PaintCmd>)> {
    let solid = || ResolvedPaint::Solid(INK);
    let path = oval(b);
    let bars = [[-20.0, 70.3, 400.0, 61.7], [-20.0, 190.1, 400.0, 33.3]];
    let bars = push_rects(b, &bars);
    let backdrop = || fill(bars, transform, solid());
    let children = [path, bars].map(|path| BooleanExpr::Leaf {
        path,
        fill_rule: NonZero,
        transform,
    });
    let boolean = BooleanExpr::Combine {
        op: BooleanOp::Subtract,
        children: children.into(),
    };
    let boolean = b.push_boolean(boolean).unwrap();
    let source = EffectSource::Path {
        path,
        fill_rule: NonZero,
        transform,
    };
    let round_rect = EffectSource::RoundRect {
        path,
        rect: [0.0, 0.0, NODE[0], NODE[1]],
        radius: 40.0,
        fill_rule: NonZero,
        transform,
        is_circle: false,
    };
    let [mut drop, mut inner] = shadow(round_rect);
    if let (PaintCmd::DropShadow { radius: a, .. }, PaintCmd::InnerShadow { radius: b, .. }) =
        (&mut drop, &mut inner)
    {
        (*a, *b) = (23.0, 31.0);
    }
    let checkers = (0..64_u8)
        .flat_map(|i| [i * 4, 255 - i * 3, (i % 8) * 31, 255])
        .collect();
    vec![
        (
            "centred dashes",
            vec![stroke(path, transform, 7.3, StrokeAlign::Center)],
        ),
        (
            "outside dashes",
            vec![stroke(path, transform, 9.1, StrokeAlign::Outside)],
        ),
        (
            "hairline",
            vec![stroke(path, transform, 0.3, StrokeAlign::Center)],
        ),
        (
            "clip",
            vec![
                PaintCmd::PushClip {
                    path,
                    fill_rule: NonZero,
                    transform,
                    inverted: false,
                },
                backdrop(),
                PaintCmd::PopClip,
            ],
        ),
        (
            "layer",
            vec![
                PaintCmd::PushIsolatedLayer {
                    opacity: 0.6,
                    blend_mode: BlendMode::Normal,
                    layer_blur_radius: None,
                    bg_blurs: Vec::new(),
                    bounds_hint: None,
                },
                fill(path, transform, photo(ImageScaleMode::Fill, 1.0)),
                PaintCmd::PopIsolatedLayer,
            ],
        ),
        (
            "vector mask",
            vec![
                PaintCmd::PushMaskGroup {
                    kind: MaskKind::Vector,
                    vector_mask: Some((path, NonZero, transform)),
                },
                PaintCmd::BeginMaskContent,
                backdrop(),
                PaintCmd::PopMaskGroup,
            ],
        ),
        (
            "Boolean",
            vec![PaintCmd::FillBoolean {
                bool_id: boolean,
                transform,
                node_size: NODE,
                paint: solid(),
                blend_mode: BlendMode::Normal,
                opacity: 1.0,
            }],
        ),
        (
            "icon",
            vec![PaintCmd::DrawSvgIcon {
                tinted_svg: ICON.to_owned(),
                transform,
                svg_size: [24.0; 2],
                node_size: NODE,
            }],
        ),
        (
            "inline image",
            vec![PaintCmd::DrawInlineImage {
                image: InlineImage::new(8, 8, checkers).unwrap(),
                transform,
                node_size: NODE,
                blend_mode: BlendMode::Normal,
                opacity: 0.9,
            }],
        ),
        ("hard shadows", shadow(source).into()),
        ("closed form shadows", vec![drop, inner]),
    ]
}

#[test]
fn every_kind_of_shape_has_the_same_bytes_in_every_frame() {
    let Some(mut gpu) = Gpu::open("every_kind_of_shape_has_the_same_bytes_in_every_frame") else {
        return;
    };
    // llvmpipe misjudges a few samples within 0.001 texel of a long edge, in whole canvases too.
    let missed = if gpu.ctx.is_software_adapter() { 4 } else { 0 };
    for (node, transform) in nodes() {
        let turned = node.starts_with("rotated");
        let count = scenes(&mut builder(), transform).len();
        for index in 0..count {
            let mut name = "";
            let dl = list(|b| {
                let (kind, commands) = scenes(b, transform).swap_remove(index);
                name = kind;
                push(b, commands);
            });
            // A turned or stretched caster has no closed form.
            if name == "closed form shadows" && (turned || node == "scaled") {
                continue;
            }
            assert_every_slice_matches(&mut gpu, &format!("{name}, {node}"), &dl, missed);
        }
    }
}
