//! Frozen CPU -> WGSL byte layouts. Every multi-byte value is little-endian.

use crate::error::{DesignError, DesignResult};
use crate::ir::{BlendMode, ImageFilters, Transform2D};
use crate::limits::{MemoryReservation, RequestMemoryBudget};
use crate::raster::display_list::PackedGradientStop;

const VEC4_SIZE: usize = 16;

pub const PAINT_KIND_SOLID: u32 = 0;
pub const PAINT_KIND_LINEAR: u32 = 1;
pub const PAINT_KIND_RADIAL: u32 = 2;
pub const PAINT_KIND_ANGULAR: u32 = 3;
pub const PAINT_KIND_DIAMOND: u32 = 4;
pub const PAINT_KIND_IMAGE: u32 = 5;

pub const PAINT_FLAG_MASK: u32 = 1;
pub const PAINT_FLAG_HIGH_WINDING: u32 = 2;
pub const PAINT_FLAG_NEAREST: u32 = 4;
pub const PAINT_FLAG_REPEAT: u32 = 8;
pub const PAINT_FLAG_IMAGE_FILTERS: u32 = 16;
pub const PAINT_FLAG_EVEN_ODD: u32 = 32;
/// Averages four nearest taps per pixel; exclusive with [`PAINT_FLAG_NEAREST`].
pub const PAINT_FLAG_MINIFIED: u32 = 64;
/// Blend mode id occupies bits 16..24 of [`PaintUniform::flags`].
pub const PAINT_BLEND_SHIFT: u32 = 16;

pub const BLUR_MODE_EXACT: u32 = 0;
pub const BLUR_MODE_DOWNSAMPLE: u32 = 1;
pub const BLUR_MODE_UPSAMPLE: u32 = 2;
/// Exact blur over a signed `Rgba16Sint` delta source.
pub const BLUR_MODE_DELTA_EXACT: u32 = 3;

pub const MORPH_OP_DILATE: u32 = 0;
pub const MORPH_OP_ERODE: u32 = 1;

pub const COMPOSITE_MODE_BG_BLUR_LERP: u32 = 0;
pub const COMPOSITE_MODE_LAYER_LERP: u32 = 1;
pub const COMPOSITE_MODE_PASSTHROUGH_LERP: u32 = 2;
pub const COMPOSITE_MODE_MASK_EXTRACT: u32 = 3;
pub const COMPOSITE_MODE_MASK_APPLY: u32 = 4;
pub const COMPOSITE_MODE_BOOLEAN_COMBINE: u32 = 5;
pub const COMPOSITE_MODE_SHADOW_TINT_KNOCKOUT: u32 = 6;
pub const COMPOSITE_MODE_DOWNSAMPLE_2X: u32 = 7;
pub const COMPOSITE_MODE_PRESENT: u32 = 8;

/// Budget-charged little-endian byte buffer; its reservation always covers the buffer's capacity.
#[derive(Debug)]
pub struct ByteWriter {
    bytes: Vec<u8>,
    reservation: MemoryReservation,
    budget: RequestMemoryBudget,
    sanitized: usize,
}

impl ByteWriter {
    pub fn new(budget: &RequestMemoryBudget) -> DesignResult<Self> {
        Self::with_capacity(budget, 0)
    }

    pub fn with_capacity(budget: &RequestMemoryBudget, bytes: usize) -> DesignResult<Self> {
        let mut writer = Self {
            bytes: Vec::new(),
            reservation: budget.try_reserve(0)?,
            budget: budget.clone(),
            sanitized: 0,
        };
        writer.reserve(bytes)?;
        Ok(writer)
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes
    }

    /// Number of NaN/Inf floats written as 0.0; callers must emit a diagnostic when it is non-zero.
    pub fn sanitized_count(&self) -> usize {
        self.sanitized
    }

    /// Splits off the reservation, which the caller must hold for as long as the bytes live.
    pub fn into_parts(self) -> (Vec<u8>, MemoryReservation) {
        (self.bytes, self.reservation)
    }

    pub fn write_u32(&mut self, value: u32) -> DesignResult<()> {
        self.append(&value.to_le_bytes())
    }

    pub fn write_i32(&mut self, value: i32) -> DesignResult<()> {
        self.append(&value.to_le_bytes())
    }

    /// Writes NaN/Inf as 0.0 and records the substitution in [`Self::sanitized_count`].
    pub fn write_f32(&mut self, value: f32) -> DesignResult<()> {
        let finite = value.is_finite();
        let stored = if finite { value } else { 0.0 };
        self.append(&stored.to_le_bytes())?;
        if !finite {
            self.sanitized = self.sanitized.saturating_add(1);
        }
        Ok(())
    }

    pub fn write_vec4_f32(&mut self, value: [f32; 4]) -> DesignResult<()> {
        self.reserve(VEC4_SIZE)?;
        value.into_iter().try_for_each(|v| self.write_f32(v))
    }

    pub fn write_vec4_u32(&mut self, value: [u32; 4]) -> DesignResult<()> {
        self.reserve(VEC4_SIZE)?;
        value.into_iter().try_for_each(|v| self.write_u32(v))
    }

    /// Zero-pads up to the next multiple of `alignment`.
    pub fn pad_to(&mut self, alignment: usize) -> DesignResult<()> {
        if alignment == 0 {
            return Err(DesignError::InvalidParams(
                "GPU buffer alignment must be non-zero".to_string(),
            ));
        }
        let target = self
            .len()
            .checked_next_multiple_of(alignment)
            .ok_or_else(|| self.size_overflow())?;
        self.reserve(target - self.len())?;
        self.bytes.resize(target, 0);
        Ok(())
    }

    fn append(&mut self, data: &[u8]) -> DesignResult<()> {
        self.reserve(data.len())?;
        self.bytes.extend_from_slice(data);
        Ok(())
    }

    fn reserve(&mut self, additional: usize) -> DesignResult<()> {
        let required = self
            .len()
            .checked_add(additional)
            .ok_or_else(|| self.size_overflow())?;
        let capacity = self.bytes.capacity();
        if required <= capacity {
            return Ok(());
        }
        match capacity.checked_mul(2) {
            Some(doubled) if doubled > required => match self.grow_to(doubled) {
                Err(DesignError::LimitExceeded { .. }) => self.grow_to(required),
                result => result,
            },
            _ => self.grow_to(required),
        }
    }

    fn grow_to(&mut self, new_capacity: usize) -> DesignResult<()> {
        let old_capacity = self.bytes.capacity();
        // Old and new buffers coexist until the swap in `reallocate`.
        let _transient = self.budget.try_reserve(old_capacity)?;
        self.reservation.resize(new_capacity)?;
        if let Err(error) = self.reallocate(new_capacity) {
            self.reservation.resize(old_capacity)?;
            return Err(error);
        }
        Ok(())
    }

    fn reallocate(&mut self, new_capacity: usize) -> DesignResult<()> {
        let mut grown: Vec<u8> = Vec::new();
        grown.try_reserve_exact(new_capacity).map_err(|error| {
            DesignError::Internal(format!(
                "GPU staging allocation of {new_capacity} bytes failed: {error}"
            ))
        })?;
        self.reservation
            .resize(grown.capacity().max(new_capacity))?;
        grown.extend_from_slice(&self.bytes);
        self.bytes = grown;
        Ok(())
    }

    fn size_overflow(&self) -> DesignError {
        DesignError::LimitExceeded {
            limit: "MAX_PEAK_REQUEST_BYTES",
            actual: u64::MAX,
            max: self.budget.limit_bytes() as u64,
        }
    }
}

/// Path vertex in target-pixel coordinates.
///
/// ```wgsl
/// struct PosVertex { @location(0) pos: vec2<f32> }
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PosVertex {
    pub pos: [f32; 2],
}

impl PosVertex {
    pub const SIZE: usize = 8;

    pub fn write(&self, out: &mut ByteWriter) -> DesignResult<()> {
        out.reserve(Self::SIZE)?;
        out.write_f32(self.pos[0])?;
        out.write_f32(self.pos[1])
    }
}

/// Gradient stop with straight (unpremultiplied) RGBA; `pos` is stored in `pos_and_pad.x`.
///
/// ```wgsl
/// struct Stop { color: vec4<f32>, pos_and_pad: vec4<f32> }
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stop {
    pub color: [f32; 4],
    pub pos: f32,
}

impl Stop {
    pub const SIZE: usize = 32;

    pub fn write(&self, out: &mut ByteWriter) -> DesignResult<()> {
        out.reserve(Self::SIZE)?;
        out.write_vec4_f32(self.color)?;
        out.write_vec4_f32([self.pos, 0.0, 0.0, 0.0])
    }
}

impl From<PackedGradientStop> for Stop {
    fn from(stop: PackedGradientStop) -> Self {
        let c = stop.color;
        Self {
            color: [c.r, c.g, c.b, c.a],
            pos: stop.position,
        }
    }
}

/// Per-draw paint parameters.
///
/// ```wgsl
/// struct PaintUniform {
///     color: vec4<f32>,         // straight RGBA solid colour
///     inv_ts_row0: vec4<f32>,   // (m00, m01, m02, 0), target px -> node-local
///     inv_ts_row1: vec4<f32>,   // (m10, m11, m12, 0)
///     paint_ts_row0: vec4<f32>, // (m00, m01, m02, 0), gradient or image transform
///     paint_ts_row1: vec4<f32>, // (m10, m11, m12, 0)
///     node_params: vec4<f32>,   // (node_w, node_h, opacity, 0)
///     kind_params: vec4<u32>,   // (paint_kind, stop_start, stop_count, flags)
///     size_params: vec4<f32>,   // (image_w, image_h, viewport_w, viewport_h)
///     filters0: vec4<f32>,      // (exposure, contrast, saturation, temperature)
///     filters1: vec4<f32>,      // (tint, highlights, shadows, 0)
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaintUniform {
    pub color: [f32; 4],
    pub inv_ts: Transform2D,
    pub paint_ts: Transform2D,
    pub node_size: [f32; 2],
    pub opacity: f32,
    pub paint_kind: u32,
    pub stop_start: u32,
    pub stop_count: u32,
    /// `PAINT_FLAG_*` bits, plus `blend_mode_id(..) << PAINT_BLEND_SHIFT`.
    pub flags: u32,
    pub image_size: [f32; 2],
    pub viewport_size: [f32; 2],
    pub filters: ImageFilters,
}

impl PaintUniform {
    pub const SIZE: usize = 160;

    pub fn write(&self, out: &mut ByteWriter) -> DesignResult<()> {
        out.reserve(Self::SIZE)?;
        out.write_vec4_f32(self.color)?;
        for ts in [&self.inv_ts, &self.paint_ts] {
            out.write_vec4_f32([ts.m00, ts.m01, ts.m02, 0.0])?;
            out.write_vec4_f32([ts.m10, ts.m11, ts.m12, 0.0])?;
        }
        let [node_w, node_h] = self.node_size;
        out.write_vec4_f32([node_w, node_h, self.opacity, 0.0])?;
        out.write_vec4_u32([
            self.paint_kind,
            self.stop_start,
            self.stop_count,
            self.flags,
        ])?;
        let [image_w, image_h] = self.image_size;
        let [viewport_w, viewport_h] = self.viewport_size;
        out.write_vec4_f32([image_w, image_h, viewport_w, viewport_h])?;
        let f = &self.filters;
        out.write_vec4_f32([f.exposure, f.contrast, f.saturation, f.temperature])?;
        out.write_vec4_f32([f.tint, f.highlights, f.shadows, 0.0])
    }
}

/// Stable shader id of a blend mode, in declaration order.
pub fn blend_mode_id(mode: BlendMode) -> u32 {
    match mode {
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
    }
}

/// Separable blur pass parameters; kernel weights live in a separate storage buffer.
///
/// ```wgsl
/// struct BlurUniform {
///     params: vec4<u32>, // (dir_x, dir_y, radius, mode)
///     size: vec4<f32>,   // (src_w, src_h, sigma, scale)
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlurUniform {
    pub dir: [u32; 2],
    pub radius: u32,
    pub mode: u32,
    pub src_size: [f32; 2],
    pub sigma: f32,
    pub scale: f32,
}

impl BlurUniform {
    pub const SIZE: usize = 32;

    pub fn write(&self, out: &mut ByteWriter) -> DesignResult<()> {
        out.reserve(Self::SIZE)?;
        out.write_vec4_u32([self.dir[0], self.dir[1], self.radius, self.mode])?;
        let [src_w, src_h] = self.src_size;
        out.write_vec4_f32([src_w, src_h, self.sigma, self.scale])
    }
}

/// Separable morphology pass parameters.
///
/// ```wgsl
/// struct MorphUniform {
///     params: vec4<u32>, // (dir_x, dir_y, radius, op)
///     size: vec4<f32>,   // (src_w, src_h, 0, 0)
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MorphUniform {
    pub dir: [u32; 2],
    pub radius: u32,
    pub op: u32,
    pub src_size: [f32; 2],
}

impl MorphUniform {
    pub const SIZE: usize = 32;

    pub fn write(&self, out: &mut ByteWriter) -> DesignResult<()> {
        out.reserve(Self::SIZE)?;
        out.write_vec4_u32([self.dir[0], self.dir[1], self.radius, self.op])?;
        out.write_vec4_f32([self.src_size[0], self.src_size[1], 0.0, 0.0])
    }
}

/// Full-screen composite pass parameters.
///
/// ```wgsl
/// struct CompositeUniform {
///     color: vec4<f32>,
///     params: vec4<f32>, // (opacity, offset_x, offset_y, 0)
///     size: vec4<f32>,   // (src_w, src_h, dst_w, dst_h)
///     modes: vec4<u32>,  // (mode, blend_mode, flags, 0)
/// }
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompositeUniform {
    pub color: [f32; 4],
    pub opacity: f32,
    pub offset: [f32; 2],
    pub src_size: [f32; 2],
    pub dst_size: [f32; 2],
    pub mode: u32,
    pub blend_mode: BlendMode,
    pub flags: u32,
}

impl CompositeUniform {
    pub const SIZE: usize = 64;

    pub fn write(&self, out: &mut ByteWriter) -> DesignResult<()> {
        out.reserve(Self::SIZE)?;
        out.write_vec4_f32(self.color)?;
        out.write_vec4_f32([self.opacity, self.offset[0], self.offset[1], 0.0])?;
        let [src_w, src_h] = self.src_size;
        let [dst_w, dst_h] = self.dst_size;
        out.write_vec4_f32([src_w, src_h, dst_w, dst_h])?;
        out.write_vec4_u32([self.mode, blend_mode_id(self.blend_mode), self.flags, 0])
    }
}

/// Row pitch for texture/buffer copies, rounded up to `wgpu::COPY_BYTES_PER_ROW_ALIGNMENT`.
pub fn aligned_bytes_per_row(width: u32, bytes_per_pixel: u32) -> DesignResult<u32> {
    width
        .checked_mul(bytes_per_pixel)
        .and_then(|row| row.checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT))
        .ok_or(DesignError::LimitExceeded {
            limit: "GPU_BYTES_PER_ROW",
            actual: u64::from(width) * u64::from(bytes_per_pixel),
            max: u64::from(u32::MAX - (wgpu::COPY_BYTES_PER_ROW_ALIGNMENT - 1)),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::ColorRgba;

    const MIB: usize = 1024 * 1024;

    fn packed(write: impl FnOnce(&mut ByteWriter) -> DesignResult<()>) -> Vec<u8> {
        let mut out = ByteWriter::new(&RequestMemoryBudget::new(MIB)).unwrap();
        write(&mut out).unwrap();
        out.into_parts().0
    }

    fn word(bytes: &[u8], offset: usize) -> [u8; 4] {
        bytes[offset..offset + 4].try_into().unwrap()
    }

    fn vec4_f32(bytes: &[u8], offset: usize) -> [f32; 4] {
        std::array::from_fn(|i| f32::from_le_bytes(word(bytes, offset + i * 4)))
    }

    fn vec4_u32(bytes: &[u8], offset: usize) -> [u32; 4] {
        std::array::from_fn(|i| u32::from_le_bytes(word(bytes, offset + i * 4)))
    }

    #[test]
    fn scalars_are_little_endian() {
        let bytes = packed(|out| {
            out.write_u32(0x0102_0304)?;
            out.write_i32(-2)?;
            out.write_f32(1.0)
        });
        assert_eq!(
            bytes,
            [4, 3, 2, 1, 0xFE, 0xFF, 0xFF, 0xFF, 0, 0, 0x80, 0x3F]
        );
    }

    #[test]
    fn pos_vertex_layout() {
        let bytes = packed(|out| PosVertex { pos: [1.5, -2.5] }.write(out));
        assert_eq!(bytes.len(), 8);
        assert_eq!(PosVertex::SIZE, 8);
        assert_eq!(f32::from_le_bytes(word(&bytes, 0)), 1.5);
        assert_eq!(f32::from_le_bytes(word(&bytes, 4)), -2.5);
    }

    #[test]
    fn stops_are_tightly_strided() {
        let stops = [0.25_f32, 0.5, 0.75].map(|position| PackedGradientStop {
            position,
            color: ColorRgba {
                r: position + 1.0,
                g: position + 2.0,
                b: position + 3.0,
                a: position + 4.0,
            },
        });
        let bytes = packed(|out| stops.iter().try_for_each(|s| Stop::from(*s).write(out)));
        assert_eq!(Stop::SIZE, 32);
        assert_eq!(bytes.len(), 96);
        for (i, p) in [0.25_f32, 0.5, 0.75].into_iter().enumerate() {
            let color = [p + 1.0, p + 2.0, p + 3.0, p + 4.0];
            assert_eq!(vec4_f32(&bytes, i * 32), color);
            assert_eq!(vec4_f32(&bytes, i * 32 + 16), [p, 0.0, 0.0, 0.0]);
        }
    }

    #[test]
    fn paint_uniform_layout() {
        let flags = PAINT_FLAG_REPEAT | (blend_mode_id(BlendMode::Luminosity) << PAINT_BLEND_SHIFT);
        let uniform = PaintUniform {
            color: [1.0, 2.0, 3.0, 4.0],
            inv_ts: Transform2D {
                m00: 5.0,
                m01: 6.0,
                m02: 7.0,
                m10: 8.0,
                m11: 9.0,
                m12: 10.0,
            },
            paint_ts: Transform2D {
                m00: 11.0,
                m01: 12.0,
                m02: 13.0,
                m10: 14.0,
                m11: 15.0,
                m12: 16.0,
            },
            node_size: [17.0, 18.0],
            opacity: 19.0,
            paint_kind: PAINT_KIND_IMAGE,
            stop_start: 20,
            stop_count: 21,
            flags,
            image_size: [22.0, 23.0],
            viewport_size: [24.0, 25.0],
            filters: ImageFilters {
                exposure: 26.0,
                contrast: 27.0,
                saturation: 28.0,
                temperature: 29.0,
                tint: 30.0,
                highlights: 31.0,
                shadows: 32.0,
            },
        };
        let bytes = packed(|out| uniform.write(out));
        assert_eq!(PaintUniform::SIZE, 160);
        assert_eq!(bytes.len(), 160);
        assert_eq!(vec4_f32(&bytes, 0), [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(vec4_f32(&bytes, 16), [5.0, 6.0, 7.0, 0.0]);
        assert_eq!(vec4_f32(&bytes, 32), [8.0, 9.0, 10.0, 0.0]);
        assert_eq!(vec4_f32(&bytes, 48), [11.0, 12.0, 13.0, 0.0]);
        assert_eq!(vec4_f32(&bytes, 64), [14.0, 15.0, 16.0, 0.0]);
        assert_eq!(vec4_f32(&bytes, 80), [17.0, 18.0, 19.0, 0.0]);
        assert_eq!(vec4_u32(&bytes, 96), [5, 20, 21, 0x0012_0008]);
        assert_eq!(vec4_f32(&bytes, 112), [22.0, 23.0, 24.0, 25.0]);
        assert_eq!(vec4_f32(&bytes, 128), [26.0, 27.0, 28.0, 29.0]);
        assert_eq!(vec4_f32(&bytes, 144), [30.0, 31.0, 32.0, 0.0]);
    }

    #[test]
    fn blur_uniform_layout() {
        let uniform = BlurUniform {
            dir: [1, 2],
            radius: 9,
            mode: BLUR_MODE_DELTA_EXACT,
            src_size: [4.0, 5.0],
            sigma: 6.0,
            scale: 7.0,
        };
        let bytes = packed(|out| uniform.write(out));
        assert_eq!(BlurUniform::SIZE, 32);
        assert_eq!(bytes.len(), 32);
        assert_eq!(vec4_u32(&bytes, 0), [1, 2, 9, 3]);
        assert_eq!(vec4_f32(&bytes, 16), [4.0, 5.0, 6.0, 7.0]);
    }

    #[test]
    fn morph_uniform_layout() {
        let uniform = MorphUniform {
            dir: [2, 3],
            radius: 9,
            op: MORPH_OP_ERODE,
            src_size: [4.0, 5.0],
        };
        let bytes = packed(|out| uniform.write(out));
        assert_eq!(MorphUniform::SIZE, 32);
        assert_eq!(bytes.len(), 32);
        assert_eq!(vec4_u32(&bytes, 0), [2, 3, 9, 1]);
        assert_eq!(vec4_f32(&bytes, 16), [4.0, 5.0, 0.0, 0.0]);
    }

    #[test]
    fn composite_uniform_layout() {
        let uniform = CompositeUniform {
            color: [1.0, 2.0, 3.0, 4.0],
            opacity: 5.0,
            offset: [6.0, 7.0],
            src_size: [8.0, 9.0],
            dst_size: [10.0, 11.0],
            mode: COMPOSITE_MODE_PRESENT,
            blend_mode: BlendMode::Multiply,
            flags: 12,
        };
        let bytes = packed(|out| uniform.write(out));
        assert_eq!(CompositeUniform::SIZE, 64);
        assert_eq!(bytes.len(), 64);
        assert_eq!(vec4_f32(&bytes, 0), [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(vec4_f32(&bytes, 16), [5.0, 6.0, 7.0, 0.0]);
        assert_eq!(vec4_f32(&bytes, 32), [8.0, 9.0, 10.0, 11.0]);
        assert_eq!(vec4_u32(&bytes, 48), [8, 3, 12, 0]);
    }

    #[test]
    fn non_finite_floats_become_zero_and_are_counted() {
        let mut out = ByteWriter::new(&RequestMemoryBudget::new(MIB)).unwrap();
        out.write_vec4_f32([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0])
            .unwrap();
        assert_eq!(vec4_f32(out.as_slice(), 0), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(out.sanitized_count(), 3);
    }

    #[test]
    fn over_cap_write_fails_without_side_effects() {
        let budget = RequestMemoryBudget::new(64);
        let mut out = ByteWriter::with_capacity(&budget, 32).unwrap();
        out.write_vec4_u32([1, 2, 3, 4]).unwrap();
        out.write_vec4_u32([5, 6, 7, 8]).unwrap();
        let before = out.as_slice().to_vec();
        let limit =
            |result: DesignResult<()>| matches!(result, Err(DesignError::LimitExceeded { .. }));
        assert!(limit(out.write_f32(f32::NAN)));
        assert!(limit(out.write_vec4_f32([f32::NAN; 4])));
        assert!(limit(PosVertex { pos: [f32::NAN; 2] }.write(&mut out)));
        assert!(limit(out.pad_to(256)));
        assert_eq!(out.as_slice(), before);
        assert_eq!(out.sanitized_count(), 0);
        assert_eq!(budget.current_bytes(), out.reservation.bytes());
        assert!(out.reservation.bytes() >= out.bytes.capacity());
        assert!(limit(ByteWriter::with_capacity(&budget, 65).map(|_| ())));
    }

    #[test]
    fn struct_write_is_atomic_when_only_a_prefix_fits() {
        let budget = RequestMemoryBudget::new(40);
        let mut out = ByteWriter::with_capacity(&budget, 16).unwrap();
        let stop = Stop {
            color: [1.0; 4],
            pos: 0.5,
        };
        assert!(stop.write(&mut out).is_err());
        assert!(out.is_empty());
        assert_eq!(budget.current_bytes(), out.reservation.bytes());
    }

    #[test]
    fn growth_retries_with_exact_size_when_doubling_exceeds_budget() {
        let budget = RequestMemoryBudget::new(80);
        let mut out = ByteWriter::with_capacity(&budget, 32).unwrap();
        out.write_vec4_u32([1; 4]).unwrap();
        out.write_vec4_u32([1; 4]).unwrap();
        out.write_u32(2).unwrap();
        assert_eq!(out.len(), 36);
        assert!(out.bytes.capacity() < 64);
        assert_eq!(budget.current_bytes(), out.reservation.bytes());
    }

    #[test]
    fn growth_charges_capacity_and_the_transient_buffer() {
        let budget = RequestMemoryBudget::new(MIB);
        let mut out = ByteWriter::new(&budget).unwrap();
        for i in 0..1000 {
            out.write_u32(i).unwrap();
            assert!(out.reservation.bytes() >= out.bytes.capacity());
            assert_eq!(budget.current_bytes(), out.reservation.bytes());
        }
        assert_eq!(out.len(), 4000);
        assert_eq!(vec4_u32(out.as_slice(), 3984), [996, 997, 998, 999]);
        assert!(budget.peak_bytes() > budget.current_bytes());
        drop(out);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn into_parts_keeps_the_charge() {
        let budget = RequestMemoryBudget::new(MIB);
        let mut out = ByteWriter::with_capacity(&budget, 64).unwrap();
        out.write_u32(7).unwrap();
        let (bytes, reservation) = out.into_parts();
        assert_eq!(bytes, [7, 0, 0, 0]);
        assert!(reservation.bytes() >= bytes.capacity());
        assert_eq!(budget.current_bytes(), reservation.bytes());
        drop(bytes);
        drop(reservation);
        assert_eq!(budget.current_bytes(), 0);
    }

    #[test]
    fn pad_to_zero_fills_and_rejects_zero_alignment() {
        let mut out = ByteWriter::new(&RequestMemoryBudget::new(MIB)).unwrap();
        out.pad_to(256).unwrap();
        assert!(out.is_empty());
        out.write_u32(u32::MAX).unwrap();
        out.pad_to(256).unwrap();
        assert_eq!(out.len(), 256);
        assert!(out.as_slice()[4..].iter().all(|b| *b == 0));
        out.pad_to(256).unwrap();
        assert_eq!(out.len(), 256);
        assert!(matches!(out.pad_to(0), Err(DesignError::InvalidParams(_))));
    }

    #[test]
    fn row_pitch_is_aligned_and_checked() {
        assert_eq!(aligned_bytes_per_row(37, 4).unwrap(), 256);
        assert_eq!(aligned_bytes_per_row(64, 4).unwrap(), 256);
        assert_eq!(aligned_bytes_per_row(65, 4).unwrap(), 512);
        assert_eq!(
            aligned_bytes_per_row(u32::MAX - 255, 1).unwrap(),
            0xFFFF_FF00
        );
        for (width, bpp) in [(u32::MAX, 4), (u32::MAX, 1), (u32::MAX - 254, 1)] {
            assert!(matches!(
                aligned_bytes_per_row(width, bpp),
                Err(DesignError::LimitExceeded { .. })
            ));
        }
    }

    #[test]
    fn blend_ids_follow_declaration_order() {
        let modes = [
            BlendMode::PassThrough,
            BlendMode::Normal,
            BlendMode::Darken,
            BlendMode::Multiply,
            BlendMode::LinearBurn,
            BlendMode::ColorBurn,
            BlendMode::Lighten,
            BlendMode::Screen,
            BlendMode::LinearDodge,
            BlendMode::ColorDodge,
            BlendMode::Overlay,
            BlendMode::SoftLight,
            BlendMode::HardLight,
            BlendMode::Difference,
            BlendMode::Exclusion,
            BlendMode::Hue,
            BlendMode::Saturation,
            BlendMode::Color,
            BlendMode::Luminosity,
        ];
        let ids: Vec<u32> = modes.into_iter().map(blend_mode_id).collect();
        assert_eq!(ids, (0..=18).collect::<Vec<u32>>());
    }
}
