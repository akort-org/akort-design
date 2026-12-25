//! An image that a paint turns inside its box.

use kurbo::Affine;

/// More than a file's f32 changes an angle.
const DEGREES_SLACK: f32 = 1e-3;

/// Quarter turns clockwise, 0 to 3.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QuarterTurns(u8);

impl QuarterTurns {
    /// `None` for an angle between two quarters.
    pub fn of_degrees(degrees: f32) -> Option<Self> {
        let quarters = (degrees / 90.0).round();
        let is_quarter = (degrees - quarters * 90.0).abs() <= DEGREES_SLACK;
        is_quarter.then(|| Self(quarters.rem_euclid(4.0) as u8))
    }

    pub fn degrees(self) -> f32 {
        f32::from(self.0) * 90.0
    }

    pub fn is_none(self) -> bool {
        self.0 == 0
    }

    /// The size of an image after the turn.
    pub fn size(self, [width, height]: [u32; 2]) -> [u32; 2] {
        if self.0 % 2 == 1 {
            [height, width]
        } else {
            [width, height]
        }
    }

    /// From the unit box of the turned image to that of the image itself.
    pub(super) fn undone(self) -> Affine {
        Affine::new(match self.0 {
            0 => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            1 => [0.0, -1.0, 1.0, 0.0, 0.0, 1.0],
            2 => [-1.0, 0.0, 0.0, -1.0, 1.0, 1.0],
            _ => [0.0, 1.0, -1.0, 0.0, 1.0, 0.0],
        })
    }
}
