use image::{ImageFormat, Rgba, RgbaImage};
use tiny_skia::{Pixmap, Transform};

use super::super::PaintGeometry;
use super::super::tests::assets::{OneAsset, Served, encode, oversized_png, small_jpeg, small_png};
use super::*;
use crate::ir::{BlendMode, FigmaRounding, Transform2D};
use crate::raster::coverage::Shape;
use crate::raster::display_list::{DisplayListBuilder, InlineImage, PathData, PathFillRule};
use crate::raster::exact::image_levels::{LevelBuilder, Premultiply};
use crate::raster::transforms::skia_to_transform2d;
use crate::traits::AssetLookup;

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const SUBSTITUTED: &str = "ImageThumbnailSubstituted";
const MISSING: &str = "MissingImageAsset";

/// `asset-image`, whose thumbnail is `asset-thumb`.
struct Pair {
    image: Option<OneAsset>,
    thumbnail: Option<OneAsset>,
}

impl Pair {
    fn stored(&self, hash: &str) -> Option<&OneAsset> {
        match hash {
            "asset-image" => self.image.as_ref(),
            "asset-thumb" => self.thumbnail.as_ref(),
            _ => None,
        }
    }
}

impl AssetLookup for Pair {
    fn get_asset(&self, hash: &str) -> Option<&[u8]> {
        self.stored(hash)?.get_asset(hash)
    }

    fn open_asset(&self, hash: &str) -> DesignResult<Option<AssetStream<'_>>> {
        self.stored(hash)
            .map_or(Ok(None), |asset| asset.open_asset(hash))
    }

    fn thumbnail_of(&self, hash: &str) -> Option<&str> {
        (hash == "asset-image").then_some("asset-thumb")
    }
}

fn solid(size: u32, color: [u8; 4]) -> Vec<u8> {
    let image = RgbaImage::from_pixel(size, size, Rgba(color));
    encode(image, ImageFormat::Png)
}

/// A red 16 px image with the given thumbnail.
fn pair(thumbnail: Option<(Vec<u8>, Served)>) -> Pair {
    Pair {
        image: Some(OneAsset {
            bytes: solid(16, RED),
            served: Served::InMemory,
        }),
        thumbnail: thumbnail.map(|(bytes, served)| OneAsset { bytes, served }),
    }
}

fn image_paint(scale_mode: ImageScaleMode, is_video_poster: bool) -> ResolvedPaint {
    ResolvedPaint::Image {
        is_direct: false,
        asset_hash: "asset-image".to_owned(),
        node_id: "n1".to_owned(),
        scale_mode,
        image_transform: None,
        scaling_factor: 0.25,
        turns: Default::default(),
        filters: None,
        is_video_poster,
    }
}

type Drawn = (Pixmap, Vec<String>, Vec<CapabilityDiagnostic>);

/// Fills a square node at `scale`; also returns the decoded hashes and the diagnostics.
fn draw(
    assets: &dyn AssetLookup,
    paint: &ResolvedPaint,
    (node, scale): (u32, u32),
) -> DesignResult<Drawn> {
    let budget = RequestMemoryBudget::default();
    let dl = DisplayListBuilder::new([0.0; 4], None, budget.clone())?.finish();
    let before = budget.current_bytes();
    let mut backend = CpuTinySkiaBackend::new(assets, budget.clone());
    let mut target = Pixmap::new(node * scale, node * scale).unwrap();
    let side = node as f32;
    let area = PathData::rect([0.0, 0.0, side, side]);
    let transform = Transform::from_scale(scale as f32, scale as f32);
    let geom = PaintGeometry {
        shape: Shape {
            outline: (&area).into(),
            fill_rule: PathFillRule::NonZero,
            place: skia_to_transform2d(transform).into(),
        },
        is_sharp_rect: true,
        cut_bounds: None,
        place: skia_to_transform2d(transform).into(),
        transform,
        node_size: [side, side],
        rows: None,
    };
    let normal = BlendMode::Normal;
    let result = backend.dispatch_paint_fill(&dl, &mut target, None, geom, paint, normal, 1.0);
    let decoded = backend.decoded_images.keys();
    let decoded = decoded.map(|variant| variant.asset_hash.clone()).collect();
    let diagnostics = backend.take_diagnostics();
    drop(backend);
    assert_eq!(budget.current_bytes(), before);
    result.map(|()| (target, decoded, diagnostics))
}

/// `(name, stored thumbnail, whether it is drawn, diagnostics)`.
type Stored<'s> = (&'s str, Option<(Vec<u8>, Served)>, bool, Vec<&'s str>);

#[test]
fn a_thumbnail_is_drawn_only_when_its_image_is_unusable_and_then_reported() {
    let png = || (solid(4, BLUE), Served::InMemory);
    let lazy = || (solid(4, BLUE), Served::Lazily);
    let garbage = || (b"not an image".to_vec(), Served::Lazily);
    let fill = image_paint(ImageScaleMode::Fill, false);
    for thumbnail in [Some(png()), Some(garbage()), None] {
        let (out, decoded, diagnostics) = draw(&pair(thumbnail), &fill, (4, 1)).unwrap();
        assert!(out.data().as_chunks::<4>().0.iter().all(|px| *px == RED));
        assert_eq!(
            (decoded, diagnostics),
            (vec!["asset-image".to_owned()], vec![])
        );
    }

    let cases: [Stored<'_>; 4] = [
        ("stored", Some(png()), true, vec![MISSING, SUBSTITUTED]),
        ("lazy", Some(lazy()), true, vec![MISSING, SUBSTITUTED]),
        (
            "garbage",
            Some(garbage()),
            false,
            vec![MISSING, "UnsupportedImageFormat"],
        ),
        ("absent", None, false, vec![MISSING, MISSING]),
    ];
    for (name, thumbnail, is_drawn, codes) in cases {
        let assets = Pair {
            image: None,
            ..pair(thumbnail)
        };
        let (out, decoded, diagnostics) = draw(&assets, &fill, (4, 1)).unwrap();
        let color = if is_drawn { BLUE } else { [0; 4] };
        assert!(
            out.data().as_chunks::<4>().0.iter().all(|px| *px == color),
            "{name}"
        );
        assert_eq!(decoded.len(), usize::from(is_drawn), "{name}");
        let found: Vec<_> = diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert_eq!(found, codes, "{name}");
    }

    // The size of a tile follows from the image, which is not known.
    let assets = Pair {
        image: None,
        ..pair(Some(png()))
    };
    let tile = image_paint(ImageScaleMode::Tile, false);
    let (_, decoded, diagnostics) = draw(&assets, &tile, (4, 1)).unwrap();
    assert!(decoded.is_empty());
    assert_eq!(diagnostics.len(), 1);
}

#[test]
fn the_smallest_level_is_the_stored_thumbnail() {
    const UNUSED: &str = "ImageThumbnailUnused";
    let fill = image_paint(ImageScaleMode::Fill, false);
    let stored = |size| Some((solid(size, BLUE), Served::InMemory));
    // Of an image of 1040 texels there are levels of 520 and 260.
    for (name, thumbnail, node, color, codes) in [
        ("smallest", stored(260), 4, BLUE, vec![]),
        ("the one before", stored(260), 400, RED, vec![]),
        ("another size", stored(130), 4, RED, vec![UNUSED]),
        ("not stored", None, 4, RED, vec![MISSING, UNUSED]),
    ] {
        let mut assets = pair(thumbnail);
        assets.image.as_mut().unwrap().bytes = solid(1040, RED);
        let (out, _, diagnostics) = draw(&assets, &fill, (node, 1)).unwrap();
        assert_eq!(out.data()[..4], color, "{name}");
        let found: Vec<_> = diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert_eq!(found, codes, "{name}");
    }
}

#[test]
fn an_image_over_a_limit_gives_way_to_its_thumbnail_or_fails() {
    let mut bytes = small_jpeg();
    bytes.resize(MAX_IMAGE_ENCODED_BYTES + 1, 0);
    let fill = image_paint(ImageScaleMode::Fill, false);
    let mut assets = Pair {
        image: Some(OneAsset {
            bytes,
            served: Served::Lazily,
        }),
        ..pair(Some((solid(4, BLUE), Served::InMemory)))
    };
    let (out, _, diagnostics) = draw(&assets, &fill, (4, 1)).unwrap();
    assert_eq!(out.data()[..4], BLUE);
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].code, SUBSTITUTED);
    assert!(diagnostics[0].message.contains("MAX_IMAGE_ENCODED_BYTES"));

    assets.thumbnail = None;
    let result = draw(&assets, &fill, (4, 1));
    assert!(matches!(result, Err(DesignError::LimitExceeded { .. })));
}

#[test]
fn a_thumbnail_that_fails_to_read_is_an_error() {
    let assets = Pair {
        image: None,
        ..pair(Some((small_png(), Served::FailingAt(8))))
    };
    let fill = image_paint(ImageScaleMode::Fill, false);
    let result = draw(&assets, &fill, (4, 1));
    assert!(matches!(result, Err(DesignError::Io(_))));
}

#[test]
fn every_way_to_decode_a_level_gives_the_texels_of_the_level_builder() {
    const SIDE: u32 = 1100;
    let image = RgbaImage::from_fn(SIDE, 700, |x, y| {
        Rgba([x, y, x * y / 5, x + 3 * y].map(|v| (v % 256) as u8))
    });
    let levels = ImageLevels::new([SIDE, 700]).unwrap();
    let filters = ImageFilters {
        exposure: 0.4,
        tint: -0.3,
        ..ImageFilters::default()
    };
    for (level, filters) in [
        (0, None),
        (1, None),
        (2, None),
        (2, FilterKey::new(filters)),
    ] {
        let mut expected = Vec::new();
        let mut builder = LevelBuilder::new(levels, level).unwrap();
        for row in image.as_raw().as_chunks::<{ SIDE as usize * 4 }>().0 {
            let mut keep = |row: &[u8]| {
                expected.extend_from_slice(row);
                Ok(())
            };
            builder.push_row(row, &mut keep).unwrap();
        }
        let texels = expected.as_chunks_mut::<4>().0;
        if let Some(filters) = filters {
            filters.adjust(texels);
        }
        for texel in texels {
            *texel = Premultiply::Stored(FigmaRounding::Plugin).texel(*texel);
        }
        let variant = ImageVariant {
            asset_hash: "asset".to_owned(),
            level,
            filters,
            premultiply: Premultiply::Stored(FigmaRounding::Plugin),
        };
        // WebP keeps every pixel but cannot be read row by row.
        for (format, served) in [
            (ImageFormat::Png, Served::InMemory),
            (ImageFormat::Png, Served::Lazily),
            (ImageFormat::WebP, Served::InMemory),
            (ImageFormat::WebP, Served::Lazily),
        ] {
            let assets = OneAsset {
                bytes: encode(image.clone(), format),
                served,
            };
            let budget = RequestMemoryBudget::default();
            let mut backend = CpuTinySkiaBackend::new(&assets, budget.clone());
            let decoded = backend.decode_variant(&variant, "n1").unwrap().unwrap();
            assert!(
                decoded.pixmap.data() == expected,
                "{format:?} {served:?} {level}"
            );
            assert_eq!(budget.current_bytes(), expected.len());
        }
    }
}

/// A level of a large PNG is made from its rows, so the whole image is never held.
#[test]
fn a_level_of_a_large_image_needs_little_memory() {
    let assets = OneAsset {
        bytes: oversized_png(),
        served: Served::Lazily,
    };
    let budget = RequestMemoryBudget::default();
    let mut backend = CpuTinySkiaBackend::new(&assets, budget.clone());
    let variant = ImageVariant {
        level: 3,
        ..ImageVariant::full("asset")
    };
    let decoded = backend.decode_variant(&variant, "n1").unwrap().unwrap();
    let level = decoded.pixmap.data().len();
    assert_eq!(level, 1024 * 574 * 4);
    assert_eq!(budget.current_bytes(), level);
    // The image itself takes 150 MB.
    assert!(budget.peak_bytes() < level + 2 * 1024 * 1024);
}

#[test]
fn jpeg_sizes_are_found_behind_long_metadata() {
    for segments in [0, 1, 3, 40] {
        let jpeg = small_jpeg();
        let mut bytes = jpeg[..2].to_vec();
        for _ in 0..segments {
            bytes.extend([0xFF, 0xE1, 0xFF, 0xFF]);
            bytes.resize(bytes.len() + 0xFFFD, 0);
        }
        bytes.extend(&jpeg[2..]);
        let assets = OneAsset {
            bytes,
            served: Served::Lazily,
        };
        let budget = RequestMemoryBudget::default();
        let mut backend = CpuTinySkiaBackend::new(&assets, budget.clone());
        let source = backend.image_source("asset", "n1").unwrap().unwrap();
        assert_eq!(source.levels.size(0), [16, 16], "{segments}");
        assert_eq!(budget.current_bytes(), 0);
    }
}

#[test]
fn reduced_images_are_tapped_but_inline_images_stay_bilinear() {
    // White only at the four taps of an 8:1 reduction, which a bilinear sample does not touch.
    let image = RgbaImage::from_fn(8, 8, |x, y| {
        let is_tap = [(3, 1), (7, 3), (1, 5), (5, 7)].contains(&(x, y));
        Rgba(if is_tap { [255; 4] } else { [0, 0, 0, 255] })
    });
    let inline = InlineImage::new(8, 8, image.as_raw().clone()).unwrap();
    let assets = OneAsset {
        bytes: encode(image, ImageFormat::Png),
        served: Served::InMemory,
    };
    let fill = image_paint(ImageScaleMode::Fill, false);
    let (out, ..) = draw(&assets, &fill, (1, 1)).unwrap();
    assert_eq!(out.data(), [255; 4]);

    let mut backend = CpuTinySkiaBackend::new(&assets, RequestMemoryBudget::default());
    let mut target = Pixmap::new(1, 1).unwrap();
    let identity = (Transform2D::identity().into(), Transform::identity());
    let normal = BlendMode::Normal;
    backend
        .draw_inline_image(
            &mut target,
            None,
            &inline,
            identity,
            [1.0; 2],
            normal,
            1.0,
            true,
        )
        .unwrap();
    assert_eq!(target.data(), [0, 0, 0, 255]);
}

#[test]
fn images_at_or_above_their_own_size_keep_their_exact_pixels() {
    let assets = OneAsset {
        bytes: small_png(),
        served: Served::InMemory,
    };
    let mut backend = CpuTinySkiaBackend::new(&assets, RequestMemoryBudget::default());
    let source = backend.decode_straight(&small_png()).unwrap().unwrap();
    let texels = source.texels.as_chunks::<4>().0;
    let fill = image_paint(ImageScaleMode::Fill, false);
    for scale in [1, 2] {
        let (out, _, diagnostics) = draw(&assets, &fill, (16, scale)).unwrap();
        assert!(diagnostics.is_empty());
        for (index, px) in (0..).zip(out.data().as_chunks::<4>().0) {
            let (x, y) = (index % (16 * scale), index / (16 * scale));
            let texel = texels[(y / scale * 16 + x / scale) as usize];
            let texel = Premultiply::Stored(FigmaRounding::DEFAULT).texel(texel);
            assert_eq!(*px, texel, "{scale}: {x},{y}");
        }
    }
}
