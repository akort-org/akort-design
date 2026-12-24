use super::*;
use crate::assets::png_budget::IMAGE_DECODE_REDUCED_CODE;
use crate::ir::{ImageScaleMode, Transform2D};
use crate::raster::cpu::CpuReplayParams;
use crate::raster::cpu::ImageVariant;
use crate::raster::display_list::{DisplayListBuilder, PaintCmd, PathFillRule};
use crate::traits::AssetLookup;

use self::assets::{OneAsset, Served, failing_assets, oversized_png, small_jpeg, small_png};

/// Image assets and the ways a store can serve them, shared with the GPU backend's tests.
pub(crate) mod assets {
    use std::io::{self, Cursor, Read};
    use std::sync::OnceLock;

    use image::{DynamicImage, GrayImage, ImageFormat, Luma, Rgb, RgbImage, Rgba, RgbaImage};

    use crate::error::DesignResult;
    use crate::ir::AssetStream;
    use crate::traits::AssetLookup;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Served {
        InMemory,
        /// Only as a stream, like the entries of a seekable archive.
        Lazily,
        /// As a stream whose reads fail once this many bytes were served.
        FailingAt(usize),
    }

    /// Knows every hash that starts with `asset`.
    #[derive(Debug)]
    pub(crate) struct OneAsset {
        pub(crate) bytes: Vec<u8>,
        pub(crate) served: Served,
    }

    impl AssetLookup for OneAsset {
        fn get_asset(&self, hash: &str) -> Option<&[u8]> {
            let found = self.served == Served::InMemory && hash.starts_with("asset");
            found.then_some(self.bytes.as_slice())
        }

        fn open_asset(&self, hash: &str) -> DesignResult<Option<AssetStream<'_>>> {
            if !hash.starts_with("asset") {
                return Ok(None);
            }
            let mut stream = AssetStream::from_slice(&self.bytes);
            if let Served::FailingAt(offset) = self.served {
                stream.reader = Box::new(Cursor::new(&self.bytes[..offset]).chain(FailingReader));
            }
            Ok(Some(stream))
        }
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("CRC mismatch"))
        }
    }

    pub(crate) fn encode(image: impl Into<DynamicImage>, format: ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        let image: DynamicImage = image.into();
        image.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    pub(crate) fn small_png() -> Vec<u8> {
        let image = RgbaImage::from_fn(16, 16, |x, y| {
            Rgba([(x * 16) as u8, (y * 16) as u8, 90, (x * y + 30) as u8])
        });
        encode(image, ImageFormat::Png)
    }

    pub(crate) fn small_jpeg() -> Vec<u8> {
        let image = RgbImage::from_fn(16, 16, |x, y| Rgb([(x * 16) as u8, (y * 16) as u8, 90]));
        encode(image, ImageFormat::Jpeg)
    }

    /// 8192x4592 pixels with a black left half and a white right half; only its reduced levels fit the limit.
    pub(crate) fn oversized_png() -> Vec<u8> {
        static PNG: OnceLock<Vec<u8>> = OnceLock::new();
        let encoded = PNG.get_or_init(|| {
            let half = |x| Luma([if x < 4096 { 0 } else { 255 }]);
            let image = GrayImage::from_fn(8192, 4592, |x, _| half(x));
            encode(image, ImageFormat::Png)
        });
        encoded.clone()
    }

    /// Streams that fail on the first read, midway, and only at the end.
    pub(crate) fn failing_assets() -> Vec<OneAsset> {
        let mut assets = Vec::new();
        for bytes in [small_png(), small_jpeg()] {
            for offset in [0, bytes.len() / 2, bytes.len()] {
                assets.push(OneAsset {
                    bytes: bytes.clone(),
                    served: Served::FailingAt(offset),
                });
            }
        }
        assets
    }
}

struct NoAssets;

impl AssetLookup for NoAssets {
    fn get_asset(&self, _: &str) -> Option<&[u8]> {
        None
    }
}

/// Replays onto a transparent target and checks that the replay gives back all its memory.
fn render(
    assets: &dyn AssetLookup,
    (width, height): (u32, u32),
    build: impl FnOnce(&mut DisplayListBuilder),
) -> (DesignResult<Pixmap>, Vec<CapabilityDiagnostic>) {
    let budget = RequestMemoryBudget::default();
    let bounds = [0.0, 0.0, width as f32, height as f32];
    let mut builder = DisplayListBuilder::new(bounds, None, budget.clone()).unwrap();
    build(&mut builder);
    let dl = builder.finish();
    let params = CpuReplayParams {
        viewport_ts: Transform::identity(),
        eff_scale: 1.0,
        band_cull_active: false,
        band_cull_pad_px: 0.0,
    };
    let mut target = Pixmap::new(width, height).unwrap();
    let mut diagnostics = Vec::new();
    let before = budget.current_bytes();
    let result = CpuTinySkiaBackend::new(assets, budget.clone()).replay_into_pixmap(
        &dl,
        &mut target,
        params,
        &mut diagnostics,
    );
    assert_eq!(budget.current_bytes(), before);
    (result.map(|()| target), diagnostics)
}

/// Fills `node_size` with an image asset, named by its hash and the node that draws it.
fn image_fill(
    builder: &mut DisplayListBuilder,
    [asset_hash, node_id]: [&str; 2],
    node_size: [f32; 2],
    (scale_mode, scaling_factor): (ImageScaleMode, f32),
) {
    let area = Rect::from_xywh(0.0, 0.0, node_size[0], node_size[1]).unwrap();
    let path = builder
        .push_tiny_skia_path(&PathBuilder::from_rect(area))
        .unwrap();
    builder
        .push_cmd(PaintCmd::FillPath {
            path,
            fill_rule: PathFillRule::NonZero,
            transform: Transform2D::identity(),
            node_size,
            paint: ResolvedPaint::Image {
                asset_hash: asset_hash.to_owned(),
                node_id: node_id.to_owned(),
                scale_mode,
                image_transform: None,
                scaling_factor,
                filters: None,
                is_video_poster: false,
            },
            blend_mode: BlendMode::Normal,
            opacity: 1.0,
        })
        .unwrap();
}

fn reported(diagnostics: &[CapabilityDiagnostic]) -> Vec<(&str, Option<&str>)> {
    diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.node_id.as_deref()))
        .collect()
}

#[test]
fn an_oversized_png_is_reported_only_where_its_full_size_is_wanted() {
    let mut assets = OneAsset {
        bytes: oversized_png(),
        served: Served::InMemory,
    };
    for served in [Served::InMemory, Served::Lazily] {
        assets.served = served;
        for (scale, codes) in [
            (1.0 / 512.0, vec![]),
            // One tile covers far more than the canvas, whose texels are those of the image.
            (
                1.0,
                vec![
                    (IMAGE_DECODE_REDUCED_CODE, Some("n1")),
                    (IMAGE_DECODE_REDUCED_CODE, Some("n2")),
                ],
            ),
        ] {
            let (result, diagnostics) = render(&assets, (32, 8), |b| {
                for node_id in ["n1", "n2", "n1"] {
                    let tile = (ImageScaleMode::Tile, scale);
                    image_fill(b, ["asset", node_id], [32.0, 8.0], tile);
                }
            });
            // One small tile is 16 px wide, whatever level it reads.
            let out = result.unwrap();
            let reds = [5, 13, 21, 29].map(|x| out.pixel(x, 3).unwrap().red());
            let expected = if scale < 1.0 {
                [0, 255, 0, 255]
            } else {
                [0; 4]
            };
            assert_eq!(reds, expected, "{served:?}");
            assert_eq!(reported(&diagnostics), codes, "{served:?}");
        }
    }
}

#[test]
fn reduced_images_are_charged_exactly_and_evicted_under_budget_pressure() {
    let assets = OneAsset {
        bytes: oversized_png(),
        served: Served::Lazily,
    };
    // Room for one reduced bitmap and the scratch of its decoder, but not for two bitmaps.
    let budget = RequestMemoryBudget::new(64 * 1024 * 1024);
    let mut backend = CpuTinySkiaBackend::new(&assets, budget.clone());
    for (hash, node_id) in [("asset-a", "n1"), ("asset-b", "n2")] {
        let variant = ImageVariant {
            level: 1,
            ..ImageVariant::full(hash)
        };
        let decoded = backend.ensure_image_decoded(&variant, [4096, 2296], node_id);
        assert!(decoded.unwrap());
        assert_eq!(backend.decoded_images.len(), 1);
        let cached = &backend.decoded_images[&variant];
        assert_eq!(
            (cached.pixmap.width(), cached.pixmap.height()),
            (4096, 2296)
        );
        assert_eq!(cached.reservation.bytes(), 4096 * 2296 * 4);
        assert_eq!(backend.decoded_images_total_bytes, 4096 * 2296 * 4);
        assert_eq!(budget.current_bytes(), 4096 * 2296 * 4);
    }
    drop(backend);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn png_with_an_oversized_native_format_renders_at_full_size() {
    const SIDE: u32 = 4200;
    const PIXELS: usize = (SIDE * SIDE) as usize;
    const { assert!(PIXELS * 4 <= MAX_IMAGE_DECODED_BYTES && PIXELS * 8 > MAX_IMAGE_DECODED_BYTES) };
    let pixel = image::Rgba([u16::MAX, 0, 0, u16::MAX]);
    let image = image::ImageBuffer::from_pixel(SIDE, SIDE, pixel);
    let assets = OneAsset {
        bytes: assets::encode(image, ImageFormat::Png),
        served: Served::InMemory,
    };
    let mut backend = CpuTinySkiaBackend::new(&assets, RequestMemoryBudget::default());
    let variant = ImageVariant::full("asset");
    let decoded = backend.ensure_image_decoded(&variant, [SIDE; 2], "n1");
    assert!(decoded.unwrap());
    let cached = &backend.decoded_images[&variant];
    assert_eq!(
        (cached.pixmap.width(), cached.pixmap.height()),
        (SIDE, SIDE)
    );
    drop(backend);

    let (result, diagnostics) = render(&assets, (4, 4), |b| {
        let fill = (ImageScaleMode::Fill, 1.0);
        image_fill(b, ["asset", "n1"], [4.0, 4.0], fill);
    });
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(result.unwrap().data(), RED.repeat(16));
}

#[test]
fn png_caps_count_the_native_size_and_skip_interlaced_files() {
    let over_caps = |size: u32, depth: u8, color_type: u8, interlace: u8| {
        let mut header = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        header.extend(size.to_be_bytes());
        header.extend(size.to_be_bytes());
        header.extend([depth, color_type, 0, 0, interlace]);
        is_png_over_caps(&header)
    };
    for (depth, color_type, expected) in [
        (8, 6, false),
        (8, 3, false),
        (16, 0, false),
        (16, 4, false),
        (16, 2, true),
        (16, 6, true),
    ] {
        let name = format!("depth {depth}, colour type {color_type}");
        assert_eq!(over_caps(5792, depth, color_type, 0), expected, "{name}");
        assert!(!over_caps(4096, depth, color_type, 0), "{name}");
        assert!(over_caps(5793, depth, color_type, 0), "{name}");
        assert!(!over_caps(5793, depth, color_type, 1), "{name}");
    }
}

#[test]
fn lazy_images_render_like_images_in_memory() {
    for bytes in [small_png(), small_jpeg()] {
        let [in_memory, lazy] = [Served::InMemory, Served::Lazily].map(|served| {
            let assets = OneAsset {
                bytes: bytes.clone(),
                served,
            };
            let (result, diagnostics) = render(&assets, (20, 20), |b| {
                let fill = (ImageScaleMode::Fill, 1.0);
                image_fill(b, ["asset", "n1"], [20.0, 20.0], fill);
            });
            assert!(diagnostics.is_empty(), "{served:?}: {diagnostics:?}");
            result.unwrap()
        });
        assert!(in_memory.data().iter().any(|&v| v != 0));
        assert!(in_memory.data() == lazy.data());
    }
}

#[test]
fn missing_and_unrecognized_lazy_images_are_reported() {
    let assets = OneAsset {
        bytes: b"not an image".to_vec(),
        served: Served::Lazily,
    };
    for (hash, code) in [
        ("absent", "MissingImageAsset"),
        ("asset", "UnsupportedImageFormat"),
    ] {
        let (result, diagnostics) = render(&assets, (4, 4), |b| {
            image_fill(b, [hash, "n1"], [4.0, 4.0], (ImageScaleMode::Fill, 1.0));
        });
        assert!(result.unwrap().data().iter().all(|&v| v == 0));
        assert_eq!(reported(&diagnostics), [(code, Some("n1"))]);
    }
}

#[test]
fn failing_reads_are_errors_without_a_diagnostic() {
    for assets in failing_assets() {
        let (result, diagnostics) = render(&assets, (4, 4), |b| {
            let fill = (ImageScaleMode::Fill, 1.0);
            image_fill(b, ["asset", "n1"], [4.0, 4.0], fill);
        });
        let served = assets.served;
        assert!(
            matches!(result, Err(DesignError::Io(_))),
            "{served:?}: {result:?}"
        );
        assert!(diagnostics.is_empty(), "{served:?}: {diagnostics:?}");
    }
}

#[test]
fn lazy_images_that_cannot_be_reduced_keep_the_encoded_cap() {
    let mut bytes = small_jpeg();
    bytes.resize(MAX_IMAGE_ENCODED_BYTES + 1, 0);
    let assets = OneAsset {
        bytes,
        served: Served::Lazily,
    };
    let (result, _) = render(&assets, (4, 4), |b| {
        let fill = (ImageScaleMode::Fill, 1.0);
        image_fill(b, ["asset", "n1"], [4.0, 4.0], fill);
    });
    assert!(matches!(
        result,
        Err(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_ENCODED_BYTES",
            ..
        })
    ));
}

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const CLEAR: [u8; 4] = [0; 4];

/// An inline image of one row of `pixels` per `width`, painted normally at full opacity.
fn inline(pixels: &[[u8; 4]], width: u32, transform: Transform2D, node_size: [f32; 2]) -> PaintCmd {
    inline_with(
        pixels,
        width,
        transform,
        node_size,
        (BlendMode::Normal, 1.0),
    )
}

fn inline_with(
    pixels: &[[u8; 4]],
    width: u32,
    transform: Transform2D,
    node_size: [f32; 2],
    (blend_mode, opacity): (BlendMode, f32),
) -> PaintCmd {
    let height = pixels.len() as u32 / width;
    PaintCmd::DrawInlineImage {
        image: InlineImage::new(width, height, pixels.concat()).unwrap(),
        transform,
        node_size,
        blend_mode,
        opacity,
    }
}

/// Draws `commands` onto a transparent 4x4 target.
fn draw(commands: Vec<PaintCmd>) -> Vec<[u8; 4]> {
    let (result, diagnostics) = render(&NoAssets, (4, 4), |b| {
        for command in commands {
            b.push_cmd(command).unwrap();
        }
    });
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let out = result.unwrap();
    out.data().as_chunks::<4>().0.to_vec()
}

#[test]
fn inline_images_keep_their_exact_pixels_at_their_own_size() {
    let pixels = [RED, [0, 128, 0, 128], CLEAR, [64, 64, 64, 64]];
    let mut offset = Transform2D::identity();
    offset.m02 = 1.0;
    offset.m12 = 1.0;
    let mut expected = [CLEAR; 16];
    for (index, pixel) in [5, 6, 9, 10].into_iter().zip(pixels) {
        expected[index] = pixel;
    }
    assert_eq!(draw(vec![inline(&pixels, 2, offset, [2.0, 2.0])]), expected);
}

#[test]
fn inline_images_stretch_over_the_node_box() {
    let out = draw(vec![inline(
        &[RED, BLUE],
        2,
        Transform2D::identity(),
        [4.0, 2.0],
    )]);
    let row = [RED, RED, BLUE, BLUE];
    assert_eq!(out, [row, row, [CLEAR; 4], [CLEAR; 4]].concat());
}

#[test]
fn inline_images_apply_opacity() {
    let paint = (BlendMode::Normal, 0.5);
    let image = inline_with(&[[255; 4]], 1, Transform2D::identity(), [4.0, 4.0], paint);
    let out = draw(vec![image]);
    assert!(
        out.iter().flatten().all(|v| (127..=128).contains(v)),
        "{out:?}"
    );
}

#[test]
fn inline_images_respect_the_active_clip() {
    let (result, _) = render(&NoAssets, (4, 4), |b| {
        let left = PathBuilder::from_rect(Rect::from_xywh(0.0, 0.0, 2.0, 4.0).unwrap());
        let path = b.push_tiny_skia_path(&left).unwrap();
        for command in [
            PaintCmd::PushClip {
                path,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                inverted: false,
            },
            inline(&[RED], 1, Transform2D::identity(), [4.0, 4.0]),
            PaintCmd::PopClip,
        ] {
            b.push_cmd(command).unwrap();
        }
    });
    let expected = [[RED, RED, CLEAR, CLEAR]; 4].concat().concat();
    assert_eq!(result.unwrap().data(), expected);
}

#[test]
fn inline_images_blend_with_what_is_below() {
    for (blend_mode, expected) in [
        (BlendMode::Normal, GREEN),
        (BlendMode::Multiply, [0, 0, 0, 255]),
        (BlendMode::LinearBurn, [0, 0, 0, 255]),
        (BlendMode::LinearDodge, [255, 255, 0, 255]),
    ] {
        let below = inline(&[RED], 1, Transform2D::identity(), [4.0, 4.0]);
        let above = inline_with(
            &[GREEN],
            1,
            Transform2D::identity(),
            [4.0, 4.0],
            (blend_mode, 1.0),
        );
        assert_eq!(draw(vec![below, above]), [expected; 16], "{blend_mode:?}");
    }
}

#[test]
fn invisible_inline_images_draw_nothing() {
    let identity = Transform2D::identity();
    let mut flat = identity;
    flat.m00 = 0.0;
    let mut collapsed = identity;
    collapsed.m01 = 1.0;
    collapsed.m10 = 1.0;
    for blend_mode in [BlendMode::Normal, BlendMode::LinearDodge] {
        for (name, transform, node_size, opacity) in [
            ("zero opacity", identity, [4.0, 4.0], 0.0),
            ("zero scale", flat, [4.0, 4.0], 1.0),
            ("singular transform", collapsed, [4.0, 4.0], 1.0),
            ("empty node", identity, [0.0, 4.0], 1.0),
            ("negative node", identity, [4.0, -4.0], 1.0),
        ] {
            let image = inline_with(&[RED], 1, transform, node_size, (blend_mode, opacity));
            assert_eq!(draw(vec![image]), [CLEAR; 16], "{name}");
        }
    }
}
