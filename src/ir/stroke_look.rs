//! Strokes that are no even line.

use serde::{Deserialize, Serialize};

use crate::ir::normalize_f32;

/// Maximum width points evaluated before falling back to an even stroke.
pub(crate) const MAX_WIDTH_POINTS: usize = 1024;
/// Upper bound on a single width point's ascent multiplier.
pub(crate) const MAX_WIDTH_ASCENT: f32 = 1024.0;
/// Upper bound on a wavering stroke's wiggle amplitude multiplier (in stroke weights).
pub(crate) const MAX_WAVE_WIGGLE: f32 = 1024.0;
/// Maximum wavering sample vertices across a stroke before falling back to an even stroke.
pub(crate) const MAX_WAVE_VERTICES: usize = 65_536;

/// How far the edges of a stroke are from its line at one place, as shares of half the weight.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WidthPoint {
    /// From 0 to 1 along the line.
    pub position: f32,
    pub ascent: f32,
    pub descent: f32,
    pub segment: i32,
}

/// A line that wavers as if drawn by hand.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DynamicStroke {
    pub frequency: f32,
    pub wiggle: f32,
    pub smoothen: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct StrokeLook {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub width_points: Vec<WidthPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamic: Option<DynamicStroke>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke_seed: Option<u64>,
}

impl StrokeLook {
    pub fn is_empty(&self) -> bool {
        self.width_points.is_empty() && self.dynamic.is_none() && self.stroke_seed.is_none()
    }

    pub fn normalize(&mut self) {
        for point in &mut self.width_points {
            for value in [&mut point.position, &mut point.ascent, &mut point.descent] {
                *value = normalize_f32(*value);
            }
        }
        if let Some(own) = &mut self.dynamic {
            for value in [&mut own.frequency, &mut own.wiggle, &mut own.smoothen] {
                *value = normalize_f32(*value);
            }
        }
    }

    pub(crate) fn has_variable_width(&self) -> bool {
        !self.width_points.is_empty()
    }

    pub(crate) fn has_wavering(&self) -> bool {
        self.dynamic.is_some_and(|own| {
            own.wiggle != 0.0 || !own.frequency.is_finite() || !own.smoothen.is_finite()
        })
    }

    /// Clamped positive wiggle amplitude in stroke weights (`0.0` when not wavering).
    pub(crate) fn max_wave_wiggle(&self) -> f32 {
        self.dynamic.map_or(0.0, |own| {
            if own.wiggle.is_finite() && own.wiggle > 0.0 {
                own.wiggle.clamp(0.0, MAX_WAVE_WIGGLE)
            } else {
                0.0
            }
        })
    }

    /// Factor by which changing widths can exceed an even stroke's half-width (`>= 1.0`).
    pub(crate) fn max_width_scale(&self) -> f32 {
        if self.width_points.is_empty() || self.width_points.len() > MAX_WIDTH_POINTS {
            return 1.0;
        }
        let mut any_valid = false;
        let mut max_ascent = 0.5_f32;
        for point in &self.width_points {
            if point.position.is_finite() && point.ascent.is_finite() {
                any_valid = true;
                max_ascent = max_ascent.max(point.ascent.clamp(0.0, MAX_WIDTH_ASCENT));
            }
        }
        if any_valid { 2.0 * max_ascent } else { 1.0 }
    }

    /// What to call each part in a message that says it is not drawn.
    pub(crate) fn undrawn_parts(&self) -> impl Iterator<Item = &'static str> {
        let wavers = self.dynamic.is_some_and(|own| own.wiggle != 0.0);
        wavers.then_some("the wavering of this stroke").into_iter()
    }
}
