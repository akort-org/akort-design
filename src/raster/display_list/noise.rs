//! Display-list specifications for Figma `NOISE` and `TEXTURE` (`GRAIN`) effects.

use crate::ir::{BlendMode, ColorRgba, Transform2D};
use crate::layout::compose_transform2d;
use crate::raster::exact::noise_field::{MAX_TEXTURE_RADIUS, NoiseKind, texture_reach_xy};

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
    pub seed: u32,
}

/// One `TEXTURE` (`GRAIN`) displacement attached to a `PushIsolatedLayer` command.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextureSpec {
    pub transform: Transform2D,
    pub node_size: [f32; 2],
    pub noise_size: [f32; 2],
    pub radius: f32,
    pub clip_to_shape: bool,
    pub seed: u32,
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

    /// Maximum `[dx, dy]` canvas-texel distance from which displacement may pull source pixels under `viewport_ts`.
    pub fn read_reach_xy_px(self, viewport_ts: Transform2D) -> [u32; 2] {
        let r = self.effective_radius();
        if r <= 0.0 {
            return [0, 0];
        }
        let canvas_from_node = compose_transform2d(viewport_ts, self.transform);
        let [rx, ry] = texture_reach_xy(canvas_from_node, r);
        let to_px = |v: f64| {
            if !v.is_finite() || v <= 0.0 {
                0
            } else {
                (v.ceil() as u64).min(1 << 24) as u32 + 2
            }
        };
        [to_px(rx), to_px(ry)]
    }

    /// Scalar canvas-texel read reach (`max(dx, dy)`) under `viewport_ts`.
    pub fn read_reach_px(self, viewport_ts: Transform2D) -> u32 {
        let [rx, ry] = self.read_reach_xy_px(viewport_ts);
        rx.max(ry)
    }

    /// Maximum `[dx, dy]` canvas-texel expansion outside the undisplaced shape (`[0, 0]` when `clip_to_shape`).
    pub fn output_reach_xy_px(self, viewport_ts: Transform2D) -> [u32; 2] {
        if self.clip_to_shape {
            [0, 0]
        } else {
            self.read_reach_xy_px(viewport_ts)
        }
    }

    /// Scalar canvas-texel expansion outside the undisplaced shape (`0` when `clip_to_shape`).
    pub fn output_reach_px(self, viewport_ts: Transform2D) -> u32 {
        let [rx, ry] = self.output_reach_xy_px(viewport_ts);
        rx.max(ry)
    }
}
