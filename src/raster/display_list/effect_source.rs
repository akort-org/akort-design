//! What casts a shadow or cuts a blur, in the display list.

use super::{BooleanId, PathFillRule, PathId};
use crate::ir::Transform2D;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EffectSource {
    Path {
        path: PathId,
        fill_rule: PathFillRule,
        transform: Transform2D,
    },
    /// A rectangle with four equal corners, whose shadow has a closed form.
    ///
    /// `rect` and `radius` cast it and already hold the command's `spread`, which then only sizes regions.
    RoundRect {
        /// The node's own outline without spread, which hides a drop shadow and clips an inner one.
        path: PathId,
        /// `[x0, y0, x1, y1]` in the space of `path`, not rounded; without area where the spread leaves nothing.
        rect: [f32; 4],
        /// Limited by `clamp_corner_radii` before the spread; 0 for square corners.
        radius: f32,
        /// Whether the node is an ellipse, whose inner shadow Figma dithers otherwise than that of a rectangle of this form.
        is_circle: bool,
        fill_rule: PathFillRule,
        transform: Transform2D,
    },
    Boolean(BooleanId),
    /// A round shape whose spread is a shape of its own, because growing coverage would square its corners.
    ///
    /// `spread_path` already holds the command's `spread`, which then only sizes regions.
    SpreadPath {
        path: PathId,
        spread_path: PathId,
        fill_rule: PathFillRule,
        transform: Transform2D,
    },
    /// A Boolean outline (e.g. a stroke ring) whose spread is a separate Boolean (`cast`), clipped to `own`.
    SpreadBoolean {
        own: BooleanId,
        cast: BooleanId,
    },
}

impl EffectSource {
    /// What casts the shadow, and what the node itself covers.
    #[cfg(feature = "gpu")]
    pub(crate) fn cast_and_own(self) -> (Self, Self) {
        match self {
            Self::SpreadPath {
                path,
                spread_path,
                fill_rule,
                transform,
            } => {
                let of = |path| Self::Path {
                    path,
                    fill_rule,
                    transform,
                };
                (of(spread_path), of(path))
            }
            Self::SpreadBoolean { own, cast } => (Self::Boolean(cast), Self::Boolean(own)),
            other => (other, other),
        }
    }

    /// The part of `spread` that the casting shape does not hold: with hard edges its coverage still has to grow by it, and a blurred shadow is drawn without it, which is reported.
    pub(crate) fn kernel_spread(self, spread: f32) -> f32 {
        match self {
            Self::Path { .. } | Self::RoundRect { .. } | Self::Boolean(_) => spread,
            Self::SpreadPath { .. } | Self::SpreadBoolean { .. } => 0.0,
        }
    }
}
