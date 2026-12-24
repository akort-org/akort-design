//! Strokes that are no even line.

use serde::{Deserialize, Serialize};

use crate::ir::normalize_f32;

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
}

impl StrokeLook {
    pub fn is_empty(&self) -> bool {
        self.width_points.is_empty() && self.dynamic.is_none()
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

    /// What to call each part in a message that says it is not drawn.
    pub(crate) fn undrawn_parts(&self) -> impl Iterator<Item = &'static str> {
        let widths = !self.width_points.is_empty();
        let wavers = self.dynamic.is_some_and(|own| own.wiggle != 0.0);
        let parts = [
            (widths, "the changing width of this stroke"),
            (wavers, "the wavering of this stroke"),
        ];
        parts
            .into_iter()
            .filter(|(is_there, _)| *is_there)
            .map(|(_, part)| part)
    }
}
