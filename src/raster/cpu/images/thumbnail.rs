//! Chooses between an image and the reduced copy of it that the file stores.

use std::io::Read;

use tiny_skia::Transform;

use super::probe_image_header;
use crate::error::DesignResult;
use crate::fs_section::design_from_io;
use crate::ir::{AssetStream, CapabilityDiagnostic};
use crate::limits::{ImageDecodeFormat, RequestMemoryBudget};
use crate::raster::cpu::CpuTinySkiaBackend;
use crate::traits::AssetLookup;

/// Bytes read to find an image's size: the first suffices for PNG and WebP, the rest are for JPEG.
const HEADER_PREFIX_LENS: [usize; 3] = [32, 4 * 1024, 128 * 1024];

/// Pixels per output pixel that a thumbnail must supply, whether or not the canvas has that many.
const THUMBNAIL_SAMPLES_PER_PX: f32 = 2.0;

impl CpuTinySkiaBackend<'_> {
    /// `canvas_ts` as it would be on the 2x canvas, so that a 1x fallback picks the same images.
    pub(crate) fn thumbnail_coverage_ts(canvas_ts: Transform, samples_per_px: f32) -> Transform {
        let scale = THUMBNAIL_SAMPLES_PER_PX / samples_per_px;
        canvas_ts.post_scale(scale, scale)
    }

    /// `Ok(Some(hash))`: draw this stored thumbnail instead; `Ok(None)`: draw the image itself;
    /// `Err(diagnostic)`: a thumbnail is named but unusable, to be reported if the image is drawn reduced.
    pub(crate) fn thumbnail_choice(
        assets: &dyn AssetLookup,
        budget: &RequestMemoryBudget,
        asset_hash: &str,
        node_id: &str,
        covers: impl FnOnce([f32; 2]) -> bool,
    ) -> DesignResult<Result<Option<String>, CapabilityDiagnostic>> {
        let Some(thumbnail) = assets
            .thumbnail_of(asset_hash)
            .filter(|thumbnail| *thumbnail != asset_hash)
        else {
            return Ok(Ok(None));
        };
        let reason = match probe_asset_size(assets, budget, thumbnail)? {
            Ok(size) => return Ok(Ok(covers(size).then(|| thumbnail.to_owned()))),
            Err(reason) => reason,
        };
        Ok(Err(CapabilityDiagnostic {
            code: "ImageThumbnailUnavailable".to_owned(),
            node_id: Some(node_id.to_owned()),
            message: format!(
                "thumbnail `{thumbnail}` of image asset `{asset_hash}` is unusable: {reason}"
            ),
        }))
    }
}

/// Size of an image asset from its header, or why it has none.
fn probe_asset_size(
    assets: &dyn AssetLookup,
    budget: &RequestMemoryBudget,
    hash: &str,
) -> DesignResult<Result<[f32; 2], &'static str>> {
    let probed = if let Some(bytes) = assets.get_asset(hash) {
        probe_image_header(bytes)
    } else if let Some(stream) = assets.open_asset(hash)? {
        probe_stream_header(stream, budget)?
    } else {
        return Ok(Err("it is missing in the asset store"));
    };
    Ok(match probed {
        None => Err("it has no readable PNG, JPEG or WebP header"),
        Some((_, 0, _) | (_, _, 0)) => Err("it has zero dimensions"),
        Some((_, w, h)) => Ok([w as f32, h as f32]),
    })
}

fn probe_stream_header(
    stream: AssetStream<'_>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<(ImageDecodeFormat, u32, u32)>> {
    let mut reader = stream.reader;
    let mut reservation = budget.try_reserve(0)?;
    let mut prefix = Vec::new();
    for len in HEADER_PREFIX_LENS {
        reservation.resize(len)?;
        let missing = len - prefix.len();
        prefix.reserve_exact(missing);
        let read = Read::by_ref(&mut reader)
            .take(missing as u64)
            .read_to_end(&mut prefix)
            .map_err(design_from_io)?;
        let probed = probe_image_header(&prefix);
        if probed.is_some() || read < missing || !prefix.starts_with(&[0xFF, 0xD8]) {
            return Ok(probed);
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use image::{ImageFormat, Rgba, RgbaImage};
    use tiny_skia::{FillRule, PathBuilder, Pixmap, Rect};

    use super::super::PaintGeometry;
    use super::super::tests::assets::{OneAsset, Served, encode, small_jpeg, small_png};
    use super::*;
    use crate::error::DesignError;
    use crate::ir::{BlendMode, ImageScaleMode};
    use crate::raster::display_list::{DisplayListBuilder, InlineImage, ResolvedPaint};

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    const UNAVAILABLE: &str = "ImageThumbnailUnavailable";

    /// `asset-image`, whose thumbnail is `asset-thumb`.
    struct Pair {
        image: OneAsset,
        thumbnail: Option<OneAsset>,
    }

    impl Pair {
        fn stored(&self, hash: &str) -> Option<&OneAsset> {
            match hash {
                "asset-image" => Some(&self.image),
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
            image: OneAsset {
                bytes: solid(16, RED),
                served: Served::InMemory,
            },
            thumbnail: thumbnail.map(|(bytes, served)| OneAsset { bytes, served }),
        }
    }

    fn image_paint(scale_mode: ImageScaleMode, is_video_poster: bool) -> ResolvedPaint {
        ResolvedPaint::Image {
            asset_hash: "asset-image".to_owned(),
            node_id: "n1".to_owned(),
            scale_mode,
            image_transform: None,
            scaling_factor: 0.25,
            filters: None,
            is_video_poster,
        }
    }

    type Drawn = (Pixmap, Vec<String>, Vec<CapabilityDiagnostic>);

    /// [`draw_sampled`] on a supersampled canvas.
    fn draw(
        assets: &dyn AssetLookup,
        paint: &ResolvedPaint,
        at: (u32, u32),
    ) -> DesignResult<Drawn> {
        draw_sampled(assets, paint, at, 2.0)
    }

    /// Fills a square node at `scale`; also returns the decoded hashes and the diagnostics.
    fn draw_sampled(
        assets: &dyn AssetLookup,
        paint: &ResolvedPaint,
        (node, scale): (u32, u32),
        samples_per_px: f32,
    ) -> DesignResult<Drawn> {
        let budget = RequestMemoryBudget::default();
        let dl = DisplayListBuilder::new([0.0; 4], None, budget.clone())?.finish();
        let before = budget.current_bytes();
        let mut backend = CpuTinySkiaBackend::new(assets, budget.clone());
        backend.samples_per_px = samples_per_px;
        let mut target = Pixmap::new(node * scale, node * scale).unwrap();
        let side = node as f32;
        let area = Rect::from_xywh(0.0, 0.0, side, side).unwrap();
        let geom = PaintGeometry {
            path: &PathBuilder::from_rect(area),
            fill_rule: FillRule::Winding,
            transform: Transform::from_scale(scale as f32, scale as f32),
            node_size: [side, side],
            rows: None,
        };
        let normal = BlendMode::Normal;
        let result = backend.dispatch_paint_fill(&dl, &mut target, None, geom, paint, normal, 1.0);
        let decoded = backend.decoded_images.keys().cloned().collect();
        let diagnostics = std::mem::take(&mut backend.diagnostics);
        drop(backend);
        assert_eq!(budget.current_bytes(), before);
        result.map(|()| (target, decoded, diagnostics))
    }

    #[test]
    fn only_the_image_that_is_drawn_is_decoded() {
        let png = || (solid(4, BLUE), Served::InMemory);
        let lazy = || (solid(4, BLUE), Served::Lazily);
        let garbage = || (b"not an image".to_vec(), Served::Lazily);
        let fill = image_paint(ImageScaleMode::Fill, false);
        let tile = image_paint(ImageScaleMode::Tile, false);
        for (name, thumbnail, paint, at, uses_thumbnail, code) in [
            ("covers", Some(png()), &fill, (4, 1), true, None),
            ("lazy", Some(lazy()), &fill, (4, 1), true, None),
            ("doubled canvas", Some(png()), &fill, (4, 2), false, None),
            ("absent", None, &fill, (4, 1), false, Some(UNAVAILABLE)),
            ("absent, not reduced", None, &fill, (16, 1), false, None),
            (
                "garbage",
                Some(garbage()),
                &fill,
                (4, 1),
                false,
                Some(UNAVAILABLE),
            ),
            ("tile", Some(png()), &tile, (4, 1), false, None),
            ("tile, absent", None, &tile, (4, 1), false, None),
        ] {
            let (out, decoded, diagnostics) = draw(&pair(thumbnail), paint, at).unwrap();
            let (color, hash) = if uses_thumbnail {
                (BLUE, "asset-thumb")
            } else {
                (RED, "asset-image")
            };
            assert!(
                out.data().as_chunks::<4>().0.iter().all(|px| *px == color),
                "{name}"
            );
            assert_eq!(decoded, [hash], "{name}");
            let codes: Vec<_> = diagnostics.iter().map(|d| d.code.as_str()).collect();
            assert_eq!(codes, Vec::from_iter(code), "{name}");
        }

        let poster = image_paint(ImageScaleMode::Fill, true);
        let (_, decoded, _) = draw(&pair(Some(png())), &poster, (4, 1)).unwrap();
        assert_eq!(decoded, ["asset-thumb"]);
    }

    #[test]
    fn thumbnails_must_cover_twice_the_output_size_on_every_canvas() {
        let fill = image_paint(ImageScaleMode::Fill, false);
        // A 10 px node in the output, drawn on a 1x and on a 2x canvas.
        for (side, covers) in [
            (10, false),
            (15, false),
            (19, false),
            (20, true),
            (24, true),
        ] {
            let assets = pair(Some((solid(side, BLUE), Served::InMemory)));
            let expected = if covers { "asset-thumb" } else { "asset-image" };
            for (scale, samples_per_px) in [(1, 1.0), (2, 2.0)] {
                let drawn = draw_sampled(&assets, &fill, (10, scale), samples_per_px);
                let (_, decoded, _) = drawn.unwrap();
                assert_eq!(decoded, [expected], "{side} px at {samples_per_px}x");
            }
        }
    }

    #[test]
    fn the_supersampled_canvas_keeps_its_coverage_transform() {
        let ts = Transform::from_row(1.3, 0.2, -0.7, 2.1, 5.5, -3.25);
        assert_eq!(CpuTinySkiaBackend::thumbnail_coverage_ts(ts, 2.0), ts);
        let doubled = CpuTinySkiaBackend::thumbnail_coverage_ts(ts, 1.0);
        assert_eq!(doubled, ts.post_scale(2.0, 2.0));
    }

    #[test]
    fn a_thumbnail_that_fails_to_read_is_an_error() {
        let assets = pair(Some((small_png(), Served::FailingAt(8))));
        let fill = image_paint(ImageScaleMode::Fill, false);
        let result = draw(&assets, &fill, (4, 1));
        assert!(matches!(result, Err(DesignError::Io(_))));
    }

    #[test]
    fn jpeg_sizes_are_found_within_the_largest_prefix() {
        for (segments, found) in [(0, true), (1, true), (3, false)] {
            let jpeg = small_jpeg();
            let mut bytes = jpeg[..2].to_vec();
            for _ in 0..segments {
                bytes.extend([0xFF, 0xE1, 0xFF, 0xFF]);
                bytes.resize(bytes.len() + 0xFFFD, 0);
            }
            bytes.extend(&jpeg[2..]);
            let assets = pair(Some((bytes, Served::Lazily)));
            let budget = RequestMemoryBudget::default();
            let mut probed = None;
            let choice =
                CpuTinySkiaBackend::thumbnail_choice(&assets, &budget, "asset-image", "n1", |s| {
                    probed = Some(s);
                    true
                });
            assert_eq!(probed, found.then_some([16.0, 16.0]), "{segments}");
            match choice.unwrap() {
                Ok(hash) => assert_eq!((hash.as_deref(), found), (Some("asset-thumb"), true)),
                Err(diagnostic) => {
                    assert_eq!((diagnostic.code.as_str(), found), (UNAVAILABLE, false));
                    assert_eq!(diagnostic.node_id.as_deref(), Some("n1"));
                    for hash in ["asset-image", "asset-thumb"] {
                        assert!(diagnostic.message.contains(hash));
                    }
                }
            }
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
        let (identity, normal) = (Transform::identity(), BlendMode::Normal);
        backend
            .draw_inline_image(&mut target, None, &inline, identity, [1.0; 2], normal, 1.0)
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
        let (source, _res) = backend.decode_image(&small_png(), false).unwrap().unwrap();
        let fill = image_paint(ImageScaleMode::Fill, false);
        for scale in [1, 2] {
            let (out, _, diagnostics) = draw(&assets, &fill, (16, scale)).unwrap();
            assert!(diagnostics.is_empty());
            for (index, px) in (0..).zip(out.pixels()) {
                let (x, y) = (index % (16 * scale), index / (16 * scale));
                let texel = source.pixel(x / scale, y / scale);
                assert_eq!(Some(*px), texel, "{scale}: {x},{y}");
            }
        }
    }
}
