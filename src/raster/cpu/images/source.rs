//! Finds which level of an image asset a paint reads, and the stored thumbnail in place of an unusable image.

use std::io::Read;

use kurbo::Affine;

use super::{is_png_over_caps, probe_image_header, streamable_png_size};
use crate::assets::png_budget::ImageReduction;
use crate::error::{DesignError, DesignResult};
use crate::fs_section::design_from_io;
use crate::ir::{AssetStream, CapabilityDiagnostic, ImageFilters, ImageScaleMode, Transform2D};
use crate::limits::{
    ImageDecodeFormat, MAX_IMAGE_DECODED_BYTES, MAX_IMAGE_EDGE, MAX_IMAGE_ENCODED_BYTES,
    RequestMemoryBudget,
};
use crate::raster::cpu::CpuTinySkiaBackend;
use crate::raster::display_list::ResolvedPaint;
use crate::raster::exact::image_levels::{
    Adjustments, ImageLevels, ImagePlacement, ImageSpace, Premultiply, QuarterTurns,
};
use crate::raster::transforms::transform2d_to_affine;
use crate::raster::{push_diagnostic_dedup_into, transform2d_to_skia};

/// Bytes read to find an image's size: the first suffices for PNG and WebP, the rest are for JPEG.
const HEADER_PREFIX_LENS: [usize; 4] = [32, 4 * 1024, 128 * 1024, 2 * 1024 * 1024];

/// The smallest node side that an image is placed in.
const MIN_NODE_SIDE: f32 = 1e-4;

/// The settings of adjustments that change something, as part of a cache key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct FilterKey([u32; 7]);

impl FilterKey {
    /// `None` for settings that leave every texel as it is.
    pub(crate) fn new(filters: ImageFilters) -> Option<Self> {
        let adjustments = Adjustments::new(filters)?;
        Some(Self(adjustments.values().map(f32::to_bits)))
    }

    /// Adjusts straight texels.
    pub(super) fn adjust(self, texels: &mut [[u8; 4]]) {
        let adjustments = Adjustments::of_values(self.0.map(f32::from_bits));
        for texel in texels {
            *texel = adjustments.texel(*texel);
        }
    }
}

/// The texels that a paint reads: one level of an asset, with its filters applied.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ImageVariant {
    pub(crate) asset_hash: String,
    pub(crate) level: u32,
    pub(crate) filters: Option<FilterKey>,
    pub(crate) premultiply: Premultiply,
}

impl ImageVariant {
    /// The image itself.
    pub(crate) fn full(asset_hash: &str) -> Self {
        Self {
            asset_hash: asset_hash.to_owned(),
            level: 0,
            filters: None,
            premultiply: Premultiply::Rounded,
        }
    }
}

/// An image paint without the names of its settings in the document.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ImagePaint<'p> {
    pub(crate) asset_hash: &'p str,
    pub(crate) node_id: &'p str,
    pub(crate) placement: ImagePlacement,
    pub(crate) turns: QuarterTurns,
    pub(crate) filters: Option<ImageFilters>,
    pub(crate) is_direct: bool,
}

impl<'p> ImagePaint<'p> {
    /// `None` for other paints; the poster of a video covers its node.
    pub(crate) fn of(paint: &'p ResolvedPaint) -> Option<Self> {
        let ResolvedPaint::Image {
            asset_hash,
            node_id,
            scale_mode,
            image_transform,
            scaling_factor,
            turns,
            filters,
            is_video_poster,
            is_direct,
        } = paint
        else {
            return None;
        };
        let (placement, filters) = if *is_video_poster {
            (ImagePlacement::Fill, None)
        } else {
            let placement = placement(*scale_mode, *image_transform, *scaling_factor);
            (placement, *filters)
        };
        Some(Self {
            asset_hash,
            node_id,
            placement,
            turns: *turns,
            filters,
            is_direct: *is_direct,
        })
    }
}

fn unmeasured_adjustments(node_id: &str) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "PaintApproximated".to_owned(),
        node_id: Some(node_id.to_owned()),
        message: "the strength or the order of the adjustments of an image is assumed; Figma's exports show them alone, at half of their range and on filtered images".to_owned(),
    }
}

/// A crop that cannot be inverted shows the whole image, and a tile without a usable scale its own size.
fn placement(mode: ImageScaleMode, crop: Option<Transform2D>, scale: f32) -> ImagePlacement {
    match mode {
        ImageScaleMode::Fill => ImagePlacement::Fill,
        ImageScaleMode::Fit => ImagePlacement::Fit,
        ImageScaleMode::Crop => crop
            .filter(|&crop| {
                let inverse = transform2d_to_skia(crop).invert();
                inverse.is_some_and(|inverse| inverse.is_finite())
            })
            .map_or(ImagePlacement::Stretch, |crop| {
                ImagePlacement::Crop(transform2d_to_affine(crop))
            }),
        ImageScaleMode::Tile => {
            let is_valid = scale.is_finite() && scale > 0.0;
            ImagePlacement::Tile(if is_valid { scale } else { 1.0 })
        }
    }
}

/// An image on the canvas: which texels to load, and which of them each sample reads.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PlacedImage {
    pub(crate) variant: ImageVariant,
    pub(crate) space: ImageSpace,
}

/// The size of an asset that can be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ImageSource {
    levels: ImageLevels,
    /// The finest level within the limit for decoded images.
    first_level: u32,
}

impl ImageSource {
    fn whole(levels: ImageLevels) -> Self {
        Self {
            levels,
            first_level: 0,
        }
    }

    /// An image that can be read row by row, of which any level may be made.
    fn streamed(levels: ImageLevels) -> DesignResult<Self> {
        let [width, height] = levels.size(0);
        if width.max(height) > MAX_IMAGE_EDGE {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_IMAGE_EDGE",
                actual: u64::from(width.max(height)),
                max: u64::from(MAX_IMAGE_EDGE),
            });
        }
        let fits = |&level: &u32| level_bytes(levels, level) <= MAX_IMAGE_DECODED_BYTES;
        let first_level = (0..=levels.last()).find(fits);
        let first_level = first_level.ok_or(DesignError::LimitExceeded {
            limit: "MAX_IMAGE_DECODED_BYTES",
            actual: level_bytes(levels, levels.last()) as u64,
            max: MAX_IMAGE_DECODED_BYTES as u64,
        })?;
        Ok(Self {
            levels,
            first_level,
        })
    }
}

/// Bytes of one level in RGBA8.
pub(super) fn level_bytes(levels: ImageLevels, level: u32) -> usize {
    let [width, height] = levels.size(level);
    super::rgba_bytes(width, height)
}

/// Size and encoding of an image, and whether its rows can be streamed.
struct Header {
    probed: Option<(ImageDecodeFormat, u32, u32)>,
    is_streamable: bool,
}

impl Header {
    fn of(bytes: &[u8]) -> Self {
        Self {
            probed: probe_image_header(bytes),
            is_streamable: streamable_png_size(bytes).is_some(),
        }
    }
}

impl CpuTinySkiaBackend<'_> {
    /// Places an image paint of either backend, on a canvas whose texel 0 is the root texel `origin`; `None` when it paints nothing. Diagnostics are reported either way.
    pub(crate) fn place_image(
        &mut self,
        paint: &ImagePaint<'_>,
        node_to_canvas: Affine,
        node_size: [f32; 2],
        origin: [i32; 2],
    ) -> DesignResult<Option<PlacedImage>> {
        let Some((asset_hash, source)) = self.usable_image(paint)? else {
            return Ok(None);
        };
        let node_size = node_size.map(|side| side.max(MIN_NODE_SIDE));
        let sampling = if paint.is_direct {
            self.sampling
        } else {
            self.sampling.in_a_layer()
        };
        let sampling = (sampling, origin);
        let place = |levels| {
            let placed = (paint.placement, paint.turns);
            ImageSpace::sampled(node_to_canvas, node_size, levels, placed, sampling)
        };
        let ImageSource {
            levels,
            first_level,
        } = source;
        let Some(space) = place(levels.starting_at(first_level)) else {
            return Ok(None);
        };
        let is_too_coarse =
            first_level > 0 && place(levels).is_some_and(|wanted| wanted.level < space.level);
        if is_too_coarse {
            let reduction = ImageReduction {
                source: levels.size(0).into(),
                reduced: space.size.into(),
                factor: 1 << space.level,
            };
            let diagnostic = reduction.diagnostic(&asset_hash, Some(paint.node_id));
            push_diagnostic_dedup_into(&mut self.diagnostics, diagnostic);
        }
        let adjustments = paint.filters.and_then(Adjustments::new);
        if let Some(own) = &adjustments
            && !(own.is_measured() && space.cubic.is_some())
        {
            let diagnostic = unmeasured_adjustments(paint.node_id);
            push_diagnostic_dedup_into(&mut self.diagnostics, diagnostic);
        }
        // The mean of a filtered image is adjusted, not its texels.
        let (space, filters) = if space.cubic.is_some() {
            let space = ImageSpace {
                adjustments,
                ..space
            };
            (space, None)
        } else {
            (space, paint.filters.and_then(FilterKey::new))
        };
        let premultiply = match space.cubic {
            Some(_) => Premultiply::Later,
            None => Premultiply::Stored(self.rounding),
        };
        let stored = self.stored_level(&asset_hash, &levels, &space, paint.node_id)?;
        let variant = match stored {
            Some(thumbnail) => ImageVariant {
                filters,
                premultiply,
                ..ImageVariant::full(&thumbnail)
            },
            None => ImageVariant {
                asset_hash,
                level: space.level,
                filters,
                premultiply,
            },
        };
        Ok(Some(PlacedImage { variant, space }))
    }

    /// The thumbnail that a file stores, if it is the level that `space` reads.
    ///
    /// Figma's smallest level is this thumbnail, and one of a JPEG was compressed again. A file without
    /// one was not saved by Figma, so its levels are only halved.
    fn stored_level(
        &mut self,
        asset_hash: &str,
        levels: &ImageLevels,
        space: &ImageSpace,
        node_id: &str,
    ) -> DesignResult<Option<String>> {
        if space.level == 0 || space.level != levels.last() {
            return Ok(None);
        }
        let assets = self.assets;
        let Some(thumbnail) = assets.thumbnail_of(asset_hash) else {
            return Ok(None);
        };
        let (reason, extra) = match self.image_source(thumbnail, node_id)? {
            Ok(source) if source.levels.size(0) == space.size => {
                return Ok(Some(thumbnail.to_owned()));
            }
            Ok(source) => (format!("it has {:?} texels", source.levels.size(0)), None),
            Err(diagnostic) => (diagnostic.message.clone(), Some(diagnostic)),
        };
        let message = format!(
            "image asset `{asset_hash}` is halved to {:?} instead of drawn from its stored thumbnail `{thumbnail}`: {reason}",
            space.size
        );
        let unused = CapabilityDiagnostic {
            code: "ImageThumbnailUnused".to_owned(),
            node_id: Some(node_id.to_owned()),
            message,
        };
        for diagnostic in extra.into_iter().chain([unused]) {
            push_diagnostic_dedup_into(&mut self.diagnostics, diagnostic);
        }
        Ok(None)
    }

    /// The image of a paint, or else its stored thumbnail, which is reported; never for tiles, which are sized in texels of the image.
    pub(super) fn usable_image(
        &mut self,
        paint: &ImagePaint<'_>,
    ) -> DesignResult<Option<(String, ImageSource)>> {
        let ImagePaint {
            asset_hash,
            node_id,
            ..
        } = *paint;
        let (reason, failure) = match self.image_source(asset_hash, node_id) {
            Ok(Ok(source)) => return Ok(Some((asset_hash.to_owned(), source))),
            Ok(Err(diagnostic)) => {
                let reason = diagnostic.message.clone();
                push_diagnostic_dedup_into(&mut self.diagnostics, diagnostic);
                (reason, None)
            }
            Err(error) if is_image_limit(&error) => (error.to_string(), Some(error)),
            Err(error) => return Err(error),
        };
        let assets = self.assets;
        let thumbnail = assets
            .thumbnail_of(asset_hash)
            .filter(|thumbnail| *thumbnail != asset_hash)
            .filter(|_| !matches!(paint.placement, ImagePlacement::Tile(_)));
        if let Some(thumbnail) = thumbnail {
            match self.image_source(thumbnail, node_id)? {
                Ok(source) => {
                    let message = format!(
                        "image asset `{asset_hash}` is drawn from its stored thumbnail `{thumbnail}`: {reason}"
                    );
                    let diagnostic = CapabilityDiagnostic {
                        code: "ImageThumbnailSubstituted".to_owned(),
                        node_id: Some(node_id.to_owned()),
                        message,
                    };
                    push_diagnostic_dedup_into(&mut self.diagnostics, diagnostic);
                    return Ok(Some((thumbnail.to_owned(), source)));
                }
                Err(diagnostic) => push_diagnostic_dedup_into(&mut self.diagnostics, diagnostic),
            }
        }
        failure.map_or(Ok(None), Err)
    }

    /// Reads the header of an asset; a diagnostic means that it is missing or not a supported image.
    fn image_source(
        &mut self,
        asset_hash: &str,
        node_id: &str,
    ) -> DesignResult<Result<ImageSource, CapabilityDiagnostic>> {
        let assets = self.assets;
        let (header, byte_len, is_lazy) = if let Some(bytes) = assets.get_asset(asset_hash) {
            (Header::of(bytes), bytes.len() as u64, false)
        } else {
            let probed = self.run_with_eviction_retry(|budget| {
                let stream = assets.open_asset(asset_hash)?;
                let probed = stream.map(|stream| {
                    let byte_len = stream.byte_len;
                    probe_stream_header(stream, budget).map(|header| (header, byte_len))
                });
                probed.transpose()
            })?;
            let Some((header, byte_len)) = probed else {
                return Ok(Err(super::missing_asset(asset_hash, node_id)));
            };
            (header, byte_len, true)
        };
        let probed = header
            .probed
            .and_then(|(format, width, height)| Some((format, ImageLevels::new([width, height])?)));
        let Some((format, levels)) = probed else {
            // Decoding finds the size, or words what is wrong.
            let decoded = self.decode_variant(&ImageVariant::full(asset_hash), node_id)?;
            return Ok(decoded.and_then(|image| {
                let levels = ImageLevels::new([image.pixmap.width(), image.pixmap.height()]);
                levels
                    .map(ImageSource::whole)
                    .ok_or_else(|| super::missing_asset(asset_hash, node_id))
            }));
        };
        if header.is_streamable {
            return ImageSource::streamed(levels).map(Ok);
        }
        if is_lazy && byte_len > MAX_IMAGE_ENCODED_BYTES as u64 {
            return Err(super::encoded_limit(byte_len));
        }
        let encoded_len = usize::try_from(byte_len).unwrap_or(usize::MAX);
        self.checked_decode_bytes(format, levels.size(0).into(), encoded_len, 0)?;
        Ok(Ok(ImageSource::whole(levels)))
    }

    /// Whether the rows of an asset in memory go through the level builder while they are decoded.
    pub(super) fn is_streamed(bytes: &[u8], level: u32) -> bool {
        is_png_over_caps(bytes) || (level > 0 && streamable_png_size(bytes).is_some())
    }
}

/// Whether an image itself is too large, unlike a request that ran out of memory.
fn is_image_limit(error: &DesignError) -> bool {
    matches!(error, DesignError::LimitExceeded { limit, .. } if limit.starts_with("MAX_IMAGE_"))
}

fn probe_stream_header(
    stream: AssetStream<'_>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Header> {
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
        let header = Header::of(&prefix);
        if header.probed.is_some() || read < missing || !prefix.starts_with(&[0xFF, 0xD8]) {
            return Ok(header);
        }
    }
    Ok(Header::of(&prefix))
}

#[cfg(test)]
#[path = "source_tests.rs"]
mod tests;
