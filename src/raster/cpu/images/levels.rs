//! Turns the rows of a decoded image into the premultiplied texels of one of its levels.

use tiny_skia::{IntSize, Pixmap};

use super::source::level_bytes;
use super::{DecodedAsset, DecodedImage, rgba_bytes};
use crate::error::{DesignError, DesignResult};
use crate::limits::{MAX_IMAGE_DECODED_BYTES, MemoryReservation, RequestMemoryBudget};
use crate::raster::exact::image_levels::{ImageLevels, LevelBuilder, Premultiply};
use crate::raster::paint::{FilterKey, filter_texels};

/// Decoded pixels before anything is lost to their alpha.
pub(super) struct StraightImage {
    pub(super) size: [u32; 2],
    pub(super) texels: Vec<u8>,
    pub(super) reservation: MemoryReservation,
}

impl StraightImage {
    pub(super) fn into_premultiplied(
        mut self,
        premultiply: Premultiply,
    ) -> DesignResult<DecodedImage> {
        for texel in self.texels.as_chunks_mut::<4>().0 {
            *texel = premultiply.texel(*texel);
        }
        let [width, height] = self.size;
        let pixmap = IntSize::from_wh(width, height)
            .and_then(|size| Pixmap::from_vec(self.texels, size))
            .ok_or_else(|| DesignError::Render("failed to wrap decoded RGBA pixmap".to_owned()))?;
        Ok((pixmap, self.reservation))
    }
}

/// Collects the rows of an image as one of its levels.
pub(super) struct LevelWriter {
    builder: LevelBuilder,
    size: [u32; 2],
    texels: Vec<u8>,
    reservation: MemoryReservation,
    _builder_reservation: MemoryReservation,
}

impl LevelWriter {
    pub(super) fn new(
        levels: ImageLevels,
        level: u32,
        budget: &RequestMemoryBudget,
    ) -> DesignResult<Self> {
        let bytes = level_bytes(levels, level);
        if bytes > MAX_IMAGE_DECODED_BYTES {
            return Err(DesignError::LimitExceeded {
                limit: "MAX_IMAGE_DECODED_BYTES",
                actual: bytes as u64,
                max: MAX_IMAGE_DECODED_BYTES as u64,
            });
        }
        let reservation = budget.try_reserve(bytes)?;
        let builder_reservation = budget.try_reserve(LevelBuilder::bytes(levels, level))?;
        let builder = LevelBuilder::new(levels, level)
            .ok_or_else(|| DesignError::Internal(format!("an image has no level {level}")))?;
        Ok(Self {
            builder,
            size: levels.size(level),
            texels: Vec::with_capacity(bytes),
            reservation,
            _builder_reservation: builder_reservation,
        })
    }

    pub(super) fn push_row(&mut self, row: &[u8]) -> DesignResult<()> {
        let texels = &mut self.texels;
        self.builder.push_row(row, &mut |halved| {
            texels.extend_from_slice(halved);
            Ok(())
        })
    }

    pub(super) fn finish(self) -> DesignResult<StraightImage> {
        let [width, height] = self.size;
        if self.texels.len() != rgba_bytes(width, height) {
            return Err(DesignError::Internal(format!(
                "a {width}x{height} image level has {} bytes",
                self.texels.len()
            )));
        }
        Ok(StraightImage {
            size: self.size,
            texels: self.texels,
            reservation: self.reservation,
        })
    }
}

/// Filters and premultiplies decoded texels.
pub(super) fn finished_asset(
    mut image: StraightImage,
    filters: Option<FilterKey>,
    premultiply: Premultiply,
) -> DesignResult<DecodedAsset> {
    if let Some(filters) = filters {
        filter_texels(image.texels.as_chunks_mut::<4>().0, filters);
    }
    let (pixmap, reservation) = image.into_premultiplied(premultiply)?;
    Ok(DecodedAsset {
        pixmap,
        reservation,
    })
}
