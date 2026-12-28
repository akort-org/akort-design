//! Little-endian binary reader and writer with explicit limits and bit-exact floats.

use super::{ListDecodeError, ListEncodeError};
use crate::ir::{
    BlendMode, BooleanOp, ColorRgba, CornerRadii, ImageFilters, ImageScaleMode, MaskKind,
    StrokeAlign, StrokeCap, StrokeJoin, Transform2D,
};
use crate::raster::display_list::PathFillRule;
use crate::raster::exact::image_levels::QuarterTurns;
use crate::raster::exact::noise_field::NoiseKind;

/// Bounded little-endian byte writer backed by a caller-owned buffer.
pub(crate) struct Writer<'a> {
    buf: &'a mut Vec<u8>,
    limit: usize,
}

impl<'a> Writer<'a> {
    pub(crate) fn new(buf: &'a mut Vec<u8>, limit: usize) -> Self {
        Self { buf, limit }
    }

    pub(crate) fn len(&self) -> usize {
        self.buf.len()
    }

    fn ensure_room(&self, add: usize) -> Result<(), ListEncodeError> {
        let next = self
            .buf
            .len()
            .checked_add(add)
            .ok_or(ListEncodeError::TooLarge { limit: self.limit })?;
        if next > self.limit {
            return Err(ListEncodeError::TooLarge { limit: self.limit });
        }
        Ok(())
    }

    pub(crate) fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), ListEncodeError> {
        self.ensure_room(bytes.len())?;
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    pub(crate) fn write_u8(&mut self, v: u8) -> Result<(), ListEncodeError> {
        self.ensure_room(1)?;
        self.buf.push(v);
        Ok(())
    }

    pub(crate) fn write_u16(&mut self, v: u16) -> Result<(), ListEncodeError> {
        self.write_bytes(&v.to_le_bytes())
    }

    pub(crate) fn write_u32(&mut self, v: u32) -> Result<(), ListEncodeError> {
        self.write_bytes(&v.to_le_bytes())
    }

    pub(crate) fn write_u64(&mut self, v: u64) -> Result<(), ListEncodeError> {
        self.write_bytes(&v.to_le_bytes())
    }

    pub(crate) fn write_bool(&mut self, v: bool) -> Result<(), ListEncodeError> {
        self.write_u8(u8::from(v))
    }

    pub(crate) fn write_f32(&mut self, v: f32) -> Result<(), ListEncodeError> {
        self.write_u32(v.to_bits())
    }

    pub(crate) fn write_f64(&mut self, v: f64) -> Result<(), ListEncodeError> {
        self.write_u64(v.to_bits())
    }

    pub(crate) fn write_f32_2(&mut self, [a, b]: [f32; 2]) -> Result<(), ListEncodeError> {
        self.write_f32(a)?;
        self.write_f32(b)
    }

    pub(crate) fn write_f32_4(&mut self, [a, b, c, d]: [f32; 4]) -> Result<(), ListEncodeError> {
        self.write_f32(a)?;
        self.write_f32(b)?;
        self.write_f32(c)?;
        self.write_f32(d)
    }

    pub(crate) fn write_f64_2(&mut self, [a, b]: [f64; 2]) -> Result<(), ListEncodeError> {
        self.write_f64(a)?;
        self.write_f64(b)
    }

    pub(crate) fn write_len(&mut self, len: usize) -> Result<(), ListEncodeError> {
        let count = u32::try_from(len).map_err(|_| ListEncodeError::TooLarge {
            limit: u32::MAX as usize,
        })?;
        self.write_u32(count)
    }

    pub(crate) fn write_str(&mut self, s: &str) -> Result<(), ListEncodeError> {
        self.write_len(s.len())?;
        self.write_bytes(s.as_bytes())
    }

    pub(super) fn patch_u32(&mut self, at: usize, value: u32) -> Result<(), ListEncodeError> {
        let end = at
            .checked_add(4)
            .ok_or(ListEncodeError::TooLarge { limit: self.limit })?;
        let slot = self
            .buf
            .get_mut(at..end)
            .ok_or(ListEncodeError::TooLarge { limit: self.limit })?;
        slot.copy_from_slice(&value.to_le_bytes());
        Ok(())
    }

    pub(crate) fn write_opt<T>(
        &mut self,
        opt: Option<&T>,
        write: impl FnOnce(&mut Self, &T) -> Result<(), ListEncodeError>,
    ) -> Result<(), ListEncodeError> {
        match opt {
            None => self.write_u8(0),
            Some(v) => {
                self.write_u8(1)?;
                write(self, v)
            }
        }
    }
}

/// Little-endian cursor over untrusted bytes.
pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    pub(crate) fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    pub(crate) fn finish(&self) -> Result<(), ListDecodeError> {
        if self.pos != self.bytes.len() {
            return Err(ListDecodeError::Invalid {
                what: "trailing bytes",
                at: self.pos,
            });
        }
        Ok(())
    }

    pub(crate) fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], ListDecodeError> {
        let start = self.pos;
        let end = start
            .checked_add(len)
            .ok_or(ListDecodeError::Truncated { at: start })?;
        let slice = self
            .bytes
            .get(start..end)
            .ok_or(ListDecodeError::Truncated { at: start })?;
        self.pos = end;
        Ok(slice)
    }

    pub(crate) fn read_array<const N: usize>(&mut self) -> Result<[u8; N], ListDecodeError> {
        let at = self.pos;
        let bytes = self.read_bytes(N)?;
        bytes
            .first_chunk::<N>()
            .copied()
            .ok_or(ListDecodeError::Truncated { at })
    }

    pub(crate) fn read_u8(&mut self) -> Result<u8, ListDecodeError> {
        let bytes = self.read_bytes(1)?;
        Ok(bytes[0])
    }

    pub(crate) fn read_u16(&mut self) -> Result<u16, ListDecodeError> {
        Ok(u16::from_le_bytes(self.read_array::<2>()?))
    }

    pub(crate) fn read_u32(&mut self) -> Result<u32, ListDecodeError> {
        Ok(u32::from_le_bytes(self.read_array::<4>()?))
    }

    pub(crate) fn read_u64(&mut self) -> Result<u64, ListDecodeError> {
        Ok(u64::from_le_bytes(self.read_array::<8>()?))
    }

    pub(crate) fn read_bool(&mut self) -> Result<bool, ListDecodeError> {
        let at = self.pos;
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(ListDecodeError::Invalid { what: "bool", at }),
        }
    }

    pub(crate) fn read_f32(&mut self) -> Result<f32, ListDecodeError> {
        Ok(f32::from_bits(self.read_u32()?))
    }

    pub(crate) fn read_f64(&mut self) -> Result<f64, ListDecodeError> {
        Ok(f64::from_bits(self.read_u64()?))
    }

    pub(crate) fn read_f32_2(&mut self) -> Result<[f32; 2], ListDecodeError> {
        Ok([self.read_f32()?, self.read_f32()?])
    }

    pub(crate) fn read_f32_4(&mut self) -> Result<[f32; 4], ListDecodeError> {
        Ok([
            self.read_f32()?,
            self.read_f32()?,
            self.read_f32()?,
            self.read_f32()?,
        ])
    }

    pub(crate) fn read_f64_2(&mut self) -> Result<[f64; 2], ListDecodeError> {
        Ok([self.read_f64()?, self.read_f64()?])
    }

    /// Reads a count and checks that `count * min_elem_bytes` fits in the remaining input.
    pub(crate) fn read_count(&mut self, min_elem_bytes: usize) -> Result<usize, ListDecodeError> {
        let at = self.pos;
        let raw = self.read_u32()?;
        let count = usize::try_from(raw).map_err(|_| ListDecodeError::Truncated { at })?;
        let needed = count
            .checked_mul(min_elem_bytes)
            .ok_or(ListDecodeError::Truncated { at })?;
        if needed > self.remaining() {
            return Err(ListDecodeError::Truncated { at });
        }
        Ok(count)
    }

    pub(crate) fn read_str_slice(&mut self) -> Result<&'a str, ListDecodeError> {
        let len = self.read_count(1)?;
        let at = self.pos;
        let bytes = self.read_bytes(len)?;
        std::str::from_utf8(bytes).map_err(|_| ListDecodeError::Invalid { what: "utf-8", at })
    }

    pub(crate) fn read_opt<T>(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<T, ListDecodeError>,
    ) -> Result<Option<T>, ListDecodeError> {
        if self.read_bool()? {
            Ok(Some(read(self)?))
        } else {
            Ok(None)
        }
    }
}

pub(super) fn write_color(out: &mut Writer<'_>, color: &ColorRgba) -> Result<(), ListEncodeError> {
    let ColorRgba { r, g, b, a } = *color;
    out.write_f32_4([r, g, b, a])
}

pub(super) fn read_color(r: &mut Reader<'_>) -> Result<ColorRgba, ListDecodeError> {
    let [red, green, blue, alpha] = r.read_f32_4()?;
    Ok(ColorRgba {
        r: red,
        g: green,
        b: blue,
        a: alpha,
    })
}

pub(super) fn write_transform(
    out: &mut Writer<'_>,
    ts: &Transform2D,
) -> Result<(), ListEncodeError> {
    let Transform2D {
        m00,
        m01,
        m02,
        m10,
        m11,
        m12,
    } = *ts;
    out.write_f32(m00)?;
    out.write_f32(m01)?;
    out.write_f32(m02)?;
    out.write_f32(m10)?;
    out.write_f32(m11)?;
    out.write_f32(m12)
}

pub(super) fn read_transform(r: &mut Reader<'_>) -> Result<Transform2D, ListDecodeError> {
    Ok(Transform2D {
        m00: r.read_f32()?,
        m01: r.read_f32()?,
        m02: r.read_f32()?,
        m10: r.read_f32()?,
        m11: r.read_f32()?,
        m12: r.read_f32()?,
    })
}

pub(super) fn write_corner_radii(
    out: &mut Writer<'_>,
    radii: &CornerRadii,
) -> Result<(), ListEncodeError> {
    let CornerRadii {
        top_left,
        top_right,
        bottom_right,
        bottom_left,
    } = *radii;
    out.write_f32_4([top_left, top_right, bottom_right, bottom_left])
}

pub(super) fn read_corner_radii(r: &mut Reader<'_>) -> Result<CornerRadii, ListDecodeError> {
    let [top_left, top_right, bottom_right, bottom_left] = r.read_f32_4()?;
    Ok(CornerRadii {
        top_left,
        top_right,
        bottom_right,
        bottom_left,
    })
}

pub(super) fn write_blend_mode(
    out: &mut Writer<'_>,
    mode: BlendMode,
) -> Result<(), ListEncodeError> {
    let tag = match mode {
        BlendMode::PassThrough => 0,
        BlendMode::Normal => 1,
        BlendMode::Darken => 2,
        BlendMode::Multiply => 3,
        BlendMode::LinearBurn => 4,
        BlendMode::ColorBurn => 5,
        BlendMode::Lighten => 6,
        BlendMode::Screen => 7,
        BlendMode::LinearDodge => 8,
        BlendMode::ColorDodge => 9,
        BlendMode::Overlay => 10,
        BlendMode::SoftLight => 11,
        BlendMode::HardLight => 12,
        BlendMode::Difference => 13,
        BlendMode::Exclusion => 14,
        BlendMode::Hue => 15,
        BlendMode::Saturation => 16,
        BlendMode::Color => 17,
        BlendMode::Luminosity => 18,
    };
    out.write_u8(tag)
}

pub(super) fn read_blend_mode(r: &mut Reader<'_>) -> Result<BlendMode, ListDecodeError> {
    let at = r.pos();
    match r.read_u8()? {
        0 => Ok(BlendMode::PassThrough),
        1 => Ok(BlendMode::Normal),
        2 => Ok(BlendMode::Darken),
        3 => Ok(BlendMode::Multiply),
        4 => Ok(BlendMode::LinearBurn),
        5 => Ok(BlendMode::ColorBurn),
        6 => Ok(BlendMode::Lighten),
        7 => Ok(BlendMode::Screen),
        8 => Ok(BlendMode::LinearDodge),
        9 => Ok(BlendMode::ColorDodge),
        10 => Ok(BlendMode::Overlay),
        11 => Ok(BlendMode::SoftLight),
        12 => Ok(BlendMode::HardLight),
        13 => Ok(BlendMode::Difference),
        14 => Ok(BlendMode::Exclusion),
        15 => Ok(BlendMode::Hue),
        16 => Ok(BlendMode::Saturation),
        17 => Ok(BlendMode::Color),
        18 => Ok(BlendMode::Luminosity),
        _ => Err(ListDecodeError::Invalid {
            what: "BlendMode",
            at,
        }),
    }
}

pub(super) fn write_fill_rule(
    out: &mut Writer<'_>,
    rule: PathFillRule,
) -> Result<(), ListEncodeError> {
    let tag = match rule {
        PathFillRule::NonZero => 0,
        PathFillRule::EvenOdd => 1,
    };
    out.write_u8(tag)
}

pub(super) fn read_fill_rule(r: &mut Reader<'_>) -> Result<PathFillRule, ListDecodeError> {
    let at = r.pos();
    match r.read_u8()? {
        0 => Ok(PathFillRule::NonZero),
        1 => Ok(PathFillRule::EvenOdd),
        _ => Err(ListDecodeError::Invalid {
            what: "PathFillRule",
            at,
        }),
    }
}

pub(super) fn write_stroke_align(
    out: &mut Writer<'_>,
    align: StrokeAlign,
) -> Result<(), ListEncodeError> {
    let tag = match align {
        StrokeAlign::Inside => 0,
        StrokeAlign::Center => 1,
        StrokeAlign::Outside => 2,
    };
    out.write_u8(tag)
}

pub(super) fn read_stroke_align(r: &mut Reader<'_>) -> Result<StrokeAlign, ListDecodeError> {
    let at = r.pos();
    match r.read_u8()? {
        0 => Ok(StrokeAlign::Inside),
        1 => Ok(StrokeAlign::Center),
        2 => Ok(StrokeAlign::Outside),
        _ => Err(ListDecodeError::Invalid {
            what: "StrokeAlign",
            at,
        }),
    }
}

pub(super) fn write_stroke_cap(
    out: &mut Writer<'_>,
    cap: StrokeCap,
) -> Result<(), ListEncodeError> {
    let tag = match cap {
        StrokeCap::None => 0,
        StrokeCap::Round => 1,
        StrokeCap::Square => 2,
        StrokeCap::LineArrow => 3,
        StrokeCap::TriangleArrow => 4,
        StrokeCap::TriangleFilled => 5,
        StrokeCap::Diamond => 6,
        StrokeCap::Circle => 7,
    };
    out.write_u8(tag)
}

pub(super) fn read_stroke_cap(r: &mut Reader<'_>) -> Result<StrokeCap, ListDecodeError> {
    let at = r.pos();
    match r.read_u8()? {
        0 => Ok(StrokeCap::None),
        1 => Ok(StrokeCap::Round),
        2 => Ok(StrokeCap::Square),
        3 => Ok(StrokeCap::LineArrow),
        4 => Ok(StrokeCap::TriangleArrow),
        5 => Ok(StrokeCap::TriangleFilled),
        6 => Ok(StrokeCap::Diamond),
        7 => Ok(StrokeCap::Circle),
        _ => Err(ListDecodeError::Invalid {
            what: "StrokeCap",
            at,
        }),
    }
}

pub(super) fn write_stroke_join(
    out: &mut Writer<'_>,
    join: StrokeJoin,
) -> Result<(), ListEncodeError> {
    let tag = match join {
        StrokeJoin::Miter => 0,
        StrokeJoin::Bevel => 1,
        StrokeJoin::Round => 2,
    };
    out.write_u8(tag)
}

pub(super) fn read_stroke_join(r: &mut Reader<'_>) -> Result<StrokeJoin, ListDecodeError> {
    let at = r.pos();
    match r.read_u8()? {
        0 => Ok(StrokeJoin::Miter),
        1 => Ok(StrokeJoin::Bevel),
        2 => Ok(StrokeJoin::Round),
        _ => Err(ListDecodeError::Invalid {
            what: "StrokeJoin",
            at,
        }),
    }
}

pub(super) fn write_image_scale_mode(
    out: &mut Writer<'_>,
    mode: ImageScaleMode,
) -> Result<(), ListEncodeError> {
    let tag = match mode {
        ImageScaleMode::Fill => 0,
        ImageScaleMode::Fit => 1,
        ImageScaleMode::Crop => 2,
        ImageScaleMode::Tile => 3,
    };
    out.write_u8(tag)
}

pub(super) fn read_image_scale_mode(r: &mut Reader<'_>) -> Result<ImageScaleMode, ListDecodeError> {
    let at = r.pos();
    match r.read_u8()? {
        0 => Ok(ImageScaleMode::Fill),
        1 => Ok(ImageScaleMode::Fit),
        2 => Ok(ImageScaleMode::Crop),
        3 => Ok(ImageScaleMode::Tile),
        _ => Err(ListDecodeError::Invalid {
            what: "ImageScaleMode",
            at,
        }),
    }
}

pub(super) fn write_image_filters(
    out: &mut Writer<'_>,
    filters: &ImageFilters,
) -> Result<(), ListEncodeError> {
    let ImageFilters {
        exposure,
        contrast,
        saturation,
        temperature,
        tint,
        highlights,
        shadows,
    } = *filters;
    out.write_f32(exposure)?;
    out.write_f32(contrast)?;
    out.write_f32(saturation)?;
    out.write_f32(temperature)?;
    out.write_f32(tint)?;
    out.write_f32(highlights)?;
    out.write_f32(shadows)
}

pub(super) fn read_image_filters(r: &mut Reader<'_>) -> Result<ImageFilters, ListDecodeError> {
    Ok(ImageFilters {
        exposure: r.read_f32()?,
        contrast: r.read_f32()?,
        saturation: r.read_f32()?,
        temperature: r.read_f32()?,
        tint: r.read_f32()?,
        highlights: r.read_f32()?,
        shadows: r.read_f32()?,
    })
}

pub(super) fn write_quarter_turns(
    out: &mut Writer<'_>,
    turns: QuarterTurns,
) -> Result<(), ListEncodeError> {
    out.write_u8(turns.count())
}

pub(super) fn read_quarter_turns(r: &mut Reader<'_>) -> Result<QuarterTurns, ListDecodeError> {
    let at = r.pos();
    let count = r.read_u8()?;
    QuarterTurns::from_count(count).ok_or(ListDecodeError::Invalid {
        what: "QuarterTurns",
        at,
    })
}

pub(super) fn write_mask_kind(out: &mut Writer<'_>, kind: MaskKind) -> Result<(), ListEncodeError> {
    let tag = match kind {
        MaskKind::Alpha => 0,
        MaskKind::Vector => 1,
        MaskKind::Luminance => 2,
    };
    out.write_u8(tag)
}

pub(super) fn read_mask_kind(r: &mut Reader<'_>) -> Result<MaskKind, ListDecodeError> {
    let at = r.pos();
    match r.read_u8()? {
        0 => Ok(MaskKind::Alpha),
        1 => Ok(MaskKind::Vector),
        2 => Ok(MaskKind::Luminance),
        _ => Err(ListDecodeError::Invalid {
            what: "MaskKind",
            at,
        }),
    }
}

pub(super) fn write_boolean_op(out: &mut Writer<'_>, op: BooleanOp) -> Result<(), ListEncodeError> {
    let tag = match op {
        BooleanOp::Union => 0,
        BooleanOp::Subtract => 1,
        BooleanOp::Intersect => 2,
        BooleanOp::Exclude => 3,
    };
    out.write_u8(tag)
}

pub(super) fn read_boolean_op(r: &mut Reader<'_>) -> Result<BooleanOp, ListDecodeError> {
    let at = r.pos();
    match r.read_u8()? {
        0 => Ok(BooleanOp::Union),
        1 => Ok(BooleanOp::Subtract),
        2 => Ok(BooleanOp::Intersect),
        3 => Ok(BooleanOp::Exclude),
        _ => Err(ListDecodeError::Invalid {
            what: "BooleanOp",
            at,
        }),
    }
}

pub(super) fn write_noise_kind(
    out: &mut Writer<'_>,
    kind: NoiseKind,
) -> Result<(), ListEncodeError> {
    let tag = match kind {
        NoiseKind::Monotone => 0,
        NoiseKind::Duotone => 1,
        NoiseKind::Multitone => 2,
    };
    out.write_u8(tag)
}

pub(super) fn read_noise_kind(r: &mut Reader<'_>) -> Result<NoiseKind, ListDecodeError> {
    let at = r.pos();
    match r.read_u8()? {
        0 => Ok(NoiseKind::Monotone),
        1 => Ok(NoiseKind::Duotone),
        2 => Ok(NoiseKind::Multitone),
        _ => Err(ListDecodeError::Invalid {
            what: "NoiseKind",
            at,
        }),
    }
}
