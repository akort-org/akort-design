//! Frames and images with an edge above 8192, which is where WebGPU's default texture limit and tiny-skia's untiled rasterizer both end.

use akort_design::ir::{ColorRgba, CornerRadii, GradientStop, RgbaImage, Transform2D};
use akort_design::ir::{EffectKind, ImageScaleMode, NodeKind, NodeRecord, Paint, PaintKind};
use akort_design::limits::{MAX_IMAGE_EDGE, MAX_RENDER_EDGE};
use akort_design::raster::exact::noise::NOISE_TILE_SIZE;
use akort_design::raster::gpu::device::GpuContext;
use akort_design::raster::{RenderBackend, encode_rgba_png_deterministic};
use sha2::{Digest, Sha256};

use crate::{
    Scene, assert_parity, effect, filled, has_diag, node, pixel_at, pixel_diff, require_gpu_or_skip,
};

const OLD_EDGE: u32 = 8192;
const THICKNESS: f32 = 24.0;
/// Texels along each side of an output pixel.
const TEXELS: f32 = 2.0;

/// Also false on hardware whose own limit is below the largest frame, where such frames are errors.
fn large_textures_or_skip(test: &str) -> bool {
    if !require_gpu_or_skip(test) {
        return false;
    }
    let ctx = GpuContext::new_headless_blocking().unwrap();
    let (adapter, device) = (ctx.adapter.limits(), &ctx.limits);
    let expected = adapter.max_texture_dimension_2d.min(MAX_RENDER_EDGE);
    assert_eq!(device.max_texture_dimension_2d, expected, "{test}");
    if expected < MAX_RENDER_EDGE {
        crate::notice(&format!("SKIP {test}: textures end at {expected} px"));
    }
    expected == MAX_RENDER_EDGE
}

/// `[along, across, length, thickness]` on a strip that runs to the right or, when `tall`, down.
fn placed([along, across, length, thickness]: [f32; 4], tall: bool) -> [f32; 4] {
    if tall {
        [across, along, thickness, length]
    } else {
        [along, across, length, thickness]
    }
}

fn gradient(tall: bool) -> Paint {
    let stop = |position, r, b| GradientStop {
        position,
        color: ColorRgba::new(r, 0.4, b, 1.0),
        token_ref: None,
    };
    let mut transform = Transform2D::identity();
    if tall {
        (transform.m00, transform.m01) = (0.0, 1.0);
        (transform.m10, transform.m11) = (1.0, 0.0);
    }
    Paint {
        kind: PaintKind::GradientLinear {
            stops: vec![stop(0.0, 1.0, 0.0), stop(1.0, 0.0, 1.0)],
            transform,
            interpolation: Default::default(),
        },
        ..Paint::default()
    }
}

/// A gradient along the whole strip, and curves, a shadow and a blur both across `seam` and at the far end.
fn strip(length: f32, seam: f32, tall: bool) -> Scene {
    let mut band = node(
        "band",
        NodeKind::Rectangle,
        placed([0.0, 0.0, length, 6.0], tall),
    );
    band.fills = vec![gradient(tall)];
    let mut nodes = vec![band];
    for (name, at) in [("seam", seam), ("end", length - 24.0)] {
        let item = |kind: NodeKind, suffix: &str, xywh: [f32; 4], rgba| -> NodeRecord {
            filled(&format!("{name}-{suffix}"), kind, placed(xywh, tall), rgba)
        };
        let mut card = item(
            NodeKind::RoundedRectangle,
            "card",
            [at - 9.0, 9.0, 18.0, 10.0],
            [0.1, 0.3, 0.8, 1.0],
        );
        card.corner_radii = CornerRadii::uniform(4.0);
        card.effects = vec![effect(EffectKind::DropShadow {
            color: ColorRgba::new(0.0, 0.0, 0.0, 0.6),
            offset_x: 1.0,
            offset_y: 2.0,
            radius: 3.0,
            spread: 0.0,
            show_shadow_behind_node: false,
        })];
        let dot = item(
            NodeKind::Ellipse,
            "dot",
            [at + 11.0, 9.0, 9.0, 11.0],
            [0.9, 0.2, 0.1, 0.8],
        );
        let mut haze = item(
            NodeKind::Rectangle,
            "haze",
            [at - 20.0, 10.0, 8.0, 8.0],
            [0.1, 0.7, 0.2, 1.0],
        );
        haze.effects = vec![effect(EffectKind::LayerBlur { radius: 2.0 })];
        nodes.extend([card, dot, haze]);
    }
    let [.., width, height] = placed([0.0, 0.0, length, THICKNESS], tall);
    Scene::board(width, height, nodes)
}

#[test]
fn frames_up_to_the_render_edge_match_the_cpu() {
    if !large_textures_or_skip("frames_up_to_the_render_edge_match_the_cpu") {
        return;
    }
    for scale in [1.0_f32, 4.0] {
        let device_px = scale * TEXELS;
        for edge in [OLD_EDGE + 200, MAX_RENDER_EDGE] {
            for tall in [false, true] {
                let mut scene = strip(
                    edge as f32 / device_px,
                    OLD_EDGE as f32 / device_px - 12.0,
                    tall,
                );
                scene.scale = scale;
                let name = format!("{edge} px at scale {scale}, tall {tall}");
                let (gpu, _) = assert_parity(&name, &scene);
                let longest = gpu.image.width.max(gpu.image.height);
                assert_eq!(longest, (edge as f32 / TEXELS) as u32, "{name}");
            }
        }
    }
}

/// Needs no GPU: tiny-skia splits longer surfaces into tiles, which must not move or drop anything.
#[test]
fn the_cpu_draws_the_same_shapes_above_the_old_edge_as_near_the_origin() {
    assert_same_shapes_above_the_old_edge(RenderBackend::Cpu);
}

#[test]
fn the_gpu_draws_the_same_shapes_above_the_old_edge_as_near_the_origin() {
    if large_textures_or_skip("the_gpu_draws_the_same_shapes_above_the_old_edge") {
        assert_same_shapes_above_the_old_edge(RenderBackend::Gpu);
    }
}

fn assert_same_shapes_above_the_old_edge(backend: RenderBackend) {
    for scale in [1.0_f32, 4.0] {
        for tall in [false, true] {
            let rows = |length: f32, seam: f32| {
                let mut scene = strip(length, seam, tall);
                scene.scale = scale;
                (scene.render(backend).image, seam * scale)
            };
            let seam = OLD_EDGE as f32 / (scale * TEXELS);
            // One noise tile from the origin, so that the dither of the shapes is the same at both places.
            let tile = NOISE_TILE_SIZE as f32 / (scale * TEXELS);
            let (near, near_at) = rows(tile + 100.0, tile);
            let (far, far_at) = rows(MAX_RENDER_EDGE as f32 / (scale * TEXELS), seam);
            // Below the gradient band, which depends on the length, and up to its antialiased seam.
            let across = (8.0 * scale) as u32..(THICKNESS * scale) as u32;
            let around = (24.0 * scale) as i32;
            for (offset, side) in
                (-around..around).flat_map(|o| across.clone().map(move |s| (o, s)))
            {
                let at = |image: &RgbaImage, origin: f32| {
                    let along = (origin as i32 + offset) as u32;
                    let [x, y] = if tall { [side, along] } else { [along, side] };
                    pixel_at(image, x, y)
                };
                let (got, want) = (at(&far, far_at), at(&near, near_at));
                let delta = got.into_iter().zip(want).map(|(a, b)| a.abs_diff(b)).max();
                assert!(
                    delta <= Some(1),
                    "{backend:?}, scale {scale}, tall {tall}, ({offset},{side}): {got:?}, not {want:?}"
                );
            }
        }
    }
}

fn image_board(image: &RgbaImage, board: [f32; 2], scale: f32) -> Scene {
    let png = encode_rgba_png_deterministic(image).unwrap();
    let hash = hex::encode(Sha256::digest(&png));
    let [width, height] = board;
    let mut target = node("target", NodeKind::Rectangle, [0.0, 0.0, width, height]);
    target.fills = vec![Paint {
        kind: PaintKind::Image {
            asset_hash: hash.clone(),
            scale_mode: ImageScaleMode::Fill,
            image_transform: None,
            scaling_factor: 1.0,
            filters: None,
            rotation: 0.0,
        },
        ..Paint::default()
    }];
    let mut scene = Scene::board(width, height, vec![target]);
    scene.assets.0.insert(hash, png);
    scene.scale = scale;
    scene
}

fn image_of(width: u32, height: u32, texel: impl Fn(u32, u32) -> [u8; 3]) -> RgbaImage {
    let texels = (0..height).flat_map(|y| (0..width).map(move |x| (x, y)));
    let pixels = texels.flat_map(|(x, y)| {
        let [r, g, b] = texel(x, y);
        [r, g, b, 255]
    });
    RgbaImage {
        width,
        height,
        pixels: pixels.collect(),
        ..RgbaImage::default()
    }
}

#[test]
fn image_fills_up_to_the_image_edge_match_the_cpu() {
    if !large_textures_or_skip("image_fills_up_to_the_image_edge_match_the_cpu") {
        return;
    }
    // Every texel lands on one pixel, and its neighbours differ, so an image that lost texels cannot pass.
    for edge in [OLD_EDGE + 200, MAX_IMAGE_EDGE] {
        for tall in [false, true] {
            let size = if tall { [16, edge] } else { [edge, 16] };
            let image = image_of(size[0], size[1], |x, y| {
                let [along, across] = if tall { [y, x] } else { [x, y] };
                [(along % 251) as u8, (along / 64) as u8, (across * 16) as u8]
            });
            let scene = image_board(&image, size.map(|side| side as f32 / 4.0), 4.0);
            let name = format!("{edge} px image, tall {tall}");
            let gpu = scene.render(RenderBackend::Gpu);
            // The CPU has no canvas of twice the width, which whole texels do not need.
            let cpu = scene.try_render(RenderBackend::Cpu).unwrap();
            assert_eq!(
                has_diag(&cpu, "SupersampleEdgeLimitFallback"),
                !tall,
                "{name}"
            );
            let diff = pixel_diff(&gpu.image, &cpu.image);
            assert_eq!(diff.changed_px, 0, "{name}: {diff}");
            let [x, y] = size.map(|side| side - 1);
            assert_eq!(pixel_at(&gpu.image, x, y), pixel_at(&image, x, y), "{name}");
        }
    }
}

#[test]
fn a_small_frame_draws_an_image_above_the_old_edge_undiminished() {
    if !large_textures_or_skip("a_small_frame_draws_an_image_above_the_old_edge") {
        return;
    }
    let image = image_of(12_000, 2_400, |x, _| {
        if x < 6_000 {
            [200, 30, 40]
        } else {
            [20, 60, 210]
        }
    });
    let scene = image_board(&image, [40.0, 8.0], 1.0);
    for backend in [RenderBackend::Cpu, RenderBackend::Gpu] {
        let out = scene.render(backend);
        assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);
        assert_eq!(pixel_at(&out.image, 10, 4), [200, 30, 40, 255], "{backend}");
        assert_eq!(pixel_at(&out.image, 30, 4), [20, 60, 210, 255], "{backend}");
    }
}
