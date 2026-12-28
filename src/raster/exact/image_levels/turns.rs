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

    pub(crate) fn count(self) -> u8 {
        self.0
    }

    pub(crate) fn from_count(count: u8) -> Option<Self> {
        (count < 4).then_some(Self(count))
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

#[cfg(test)]
mod tests {
    use super::QuarterTurns;

    #[test]
    fn quarter_turns_count_round_trips_below_four() {
        for count in 0..4 {
            let turns = QuarterTurns::from_count(count).expect("valid quarter turn count");
            assert_eq!(turns.count(), count);
            assert_eq!(turns.degrees(), f32::from(count) * 90.0);
        }
        for bad in 4..=u8::MAX {
            assert_eq!(QuarterTurns::from_count(bad), None);
        }
    }
}
