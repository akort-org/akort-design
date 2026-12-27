//! Display-list specifications for Figma `NOISE` and `TEXTURE` (`GRAIN`) effects.

use crate::ir::{BlendMode, ColorRgba, Transform2D};
use crate::raster::exact::noise_field::{MAX_TEXTURE_RADIUS, NoiseKind, TEXTURE_REACH_FACTOR};

/// One `NOISE` pass applied `SRC_ATOP` over the current isolated layer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseSpec {
    pub kind: NoiseKind,
    pub transform: Transform2D,
    pub node_size: [f32; 2],
    pub noise_size: [f32; 2],
    pub density: f32,
    pub color: ColorRgba,
    pub secondary_color: ColorRgba,
    pub opacity: f32,
    pub blend_mode: BlendMode,
}

/// One `TEXTURE` (`GRAIN`) displacement attached to a `PushIsolatedLayer` command.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextureSpec {
    pub transform: Transform2D,
    pub node_size: [f32; 2],
    pub noise_size: [f32; 2],
    pub radius: f32,
    pub clip_to_shape: bool,
}

impl TextureSpec {
    /// Clamped finite radius in design units (`0.0` if non-positive or non-finite).
    pub fn effective_radius(self) -> f32 {
        if !self.radius.is_finite() || self.radius <= 0.0 {
            0.0
        } else {
            self.radius.min(MAX_TEXTURE_RADIUS)
        }
    }

    /// Maximum canvas-texel distance from which displacement may pull source pixels.
    pub fn read_reach_px(self, eff_scale: f32) -> u32 {
        let r = self.effective_radius();
        if r <= 0.0 || !eff_scale.is_finite() || eff_scale <= 0.0 {
            return 0;
        }
        let reach = TEXTURE_REACH_FACTOR * f64::from(r) * f64::from(eff_scale);
        (reach.ceil() as u64).min(1 << 24) as u32 + 2
    }

    /// Maximum canvas-texel expansion outside the undisplaced shape (`0` when `clip_to_shape`).
    pub fn output_reach_px(self, eff_scale: f32) -> u32 {
        if self.clip_to_shape {
            0
        } else {
            self.read_reach_px(eff_scale)
        }
    }
}
