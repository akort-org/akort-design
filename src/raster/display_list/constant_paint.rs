use super::ResolvedPaint;
use crate::ir::ColorRgba;

/// The colour that `ResolvedPaint::Constant` holds premultiplied.
pub(crate) fn straight_color([r, g, b, a]: [f32; 4]) -> ColorRgba {
    if a > 0.0 {
        ColorRgba::new(r / a, g / a, b / a, a)
    } else {
        ColorRgba::new(0.0, 0.0, 0.0, 0.0)
    }
}

impl ResolvedPaint {
    /// The straight colour of a paint that is the same everywhere.
    pub(crate) fn constant_color(&self) -> Option<ColorRgba> {
        match *self {
            Self::Solid(color) => Some(color),
            Self::Constant(color) => Some(straight_color(color)),
            Self::LinearGradient { .. }
            | Self::RadialGradient { .. }
            | Self::AngularGradient { .. }
            | Self::DiamondGradient { .. }
            | Self::Pattern { .. }
            | Self::Image { .. } => None,
        }
    }
}
