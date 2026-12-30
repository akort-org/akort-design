//! Turns the rows of a decoded image into the premultiplied texels of one of its levels.

use std::io::{Cursor, Read};

use tiny_skia::{IntSize, Pixmap};

use super::source::FilterKey;
use super::source::level_bytes;
use super::{
    DecodedAsset, DecodedImage, PNG_HEADER_LEN, design_from_io, rgba_bytes, streamable_png_size,
};
use crate::assets::reduce::stream_png_rows;
use crate::error::{DesignError, DesignResult};
use crate::ir::AssetStream;
use crate::limits::{
    DesignLimits, MAX_IMAGE_DECODED_BYTES, MemoryReservation, RequestMemoryBudget,
};
use crate::raster::exact::image_levels::{ImageLevels, LevelBuilder, Premultiply};
use crate::raster::exact::lattice::{ImageAlphaMask, ImageAlphaMaskWriter};

/// Streams a non-interlaced PNG's base alpha into a 1-bit `ImageAlphaMask` without decoding full RGBA; `None` if not a streamable PNG.
pub(super) fn stream_png_alpha_mask(
    stream: AssetStream<'_>,
    budget: &RequestMemoryBudget,
) -> DesignResult<Option<Option<ImageAlphaMask>>> {
    let AssetStream {
        byte_len,
        mut reader,
    } = stream;
    let header_len = usize::try_from(byte_len).map_or(PNG_HEADER_LEN, |n| n.min(PNG_HEADER_LEN));
    let mut header = vec![0; header_len];
    reader.read_exact(&mut header).map_err(design_from_io)?;
    let Some((w, h)) = streamable_png_size(&header) else {
        return Ok(None);
    };
    let _span = crate::perf::span(crate::perf::Stage::ImageDecode);
    let mut writer = ImageAlphaMaskWriter::new([w, h], budget)?;
    let stream = AssetStream {
        byte_len,
        reader: Box::new(Cursor::new(header).chain(reader)),
    };
    let mut push = |row: &[u8]| writer.push_row(row);
    match stream_png_rows(stream, &DesignLimits::default(), budget, &mut push) {
        Ok(()) => Ok(Some(writer.finish())),
        Err(DesignError::Validation(_)) => Ok(Some(None)),
        Err(error) => Err(error),
    }
}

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
        filters.adjust(image.texels.as_chunks_mut::<4>().0);
    }
    let (pixmap, reservation) = image.into_premultiplied(premultiply)?;
    Ok(DecodedAsset {
        pixmap,
        reservation,
    })
}
