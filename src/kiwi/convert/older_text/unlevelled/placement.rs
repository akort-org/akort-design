//! How the first version wrote a placement. Its rounding must stay as it was: it tells an untouched place from a moved one.

use crate::ir::{Transform2D, normalize_f32};
use crate::layout::compose_transform2d;

pub(super) struct Written {
    pub(super) transform: Transform2D,
    pub(super) rotation: f32,
    pub(super) flips: [bool; 2],
}

fn angle(y: f32, x: f32) -> f32 {
    half_turn(y.atan2(x).to_degrees())
}

fn half_turn(degrees: f32) -> f32 {
    let degrees = normalize_f32(degrees);
    if (degrees + 180.0).abs() < 1e-4 {
        180.0
    } else {
        degrees
    }
}

/// What that version wrote for the stored placement `t` of a layer of this size.
pub(super) fn written(t: Transform2D, [width, height]: [f32; 2], flips_both: bool) -> Written {
    let across = t.m00 * t.m00 + t.m10 * t.m10;
    let down = t.m01 * t.m01 + t.m11 * t.m11;
    let dot = t.m00 * t.m01 + t.m10 * t.m11;
    if (across - 1.0).abs() >= 1e-3 || (down - 1.0).abs() >= 1e-3 || dot.abs() >= 1e-3 {
        let mut transform = t;
        transform.normalize();
        return Written {
            transform,
            rotation: 0.0,
            flips: [false; 2],
        };
    }
    let upright = angle(t.m10, t.m00);
    let (rotation, flips) = if t.m00 * t.m11 - t.m01 * t.m10 < 0.0 {
        let mirrored = angle(-t.m10, -t.m00);
        if upright.abs() < mirrored.abs() {
            (upright, [false, true])
        } else {
            (mirrored, [true, false])
        }
    } else if flips_both {
        let half = if upright > 0.0 { -180.0 } else { 180.0 };
        (half_turn(upright + half), [true, true])
    } else {
        (upright, [false, false])
    };

    let [w, h] = [width, height].map(|side| if side.is_finite() { side.max(0.0) } else { 0.0 });
    let mut turn = Transform2D::identity();
    if rotation.abs() > 1e-4 {
        let (cx, cy) = (w * 0.5, h * 0.5);
        let (sin, cos) = rotation.to_radians().sin_cos();
        let about_centre = Transform2D {
            m00: cos,
            m01: -sin,
            m02: cx - cx * cos + cy * sin,
            m10: sin,
            m11: cos,
            m12: cy - cx * sin - cy * cos,
        };
        turn = compose_transform2d(turn, about_centre);
    }
    if flips != [false; 2] {
        let axis = |flip: bool, side: f32| if flip { (-1.0, side) } else { (1.0, 0.0) };
        let ((m00, m02), (m11, m12)) = (axis(flips[0], w), axis(flips[1], h));
        let mirror = Transform2D {
            m00,
            m01: 0.0,
            m02,
            m10: 0.0,
            m11,
            m12,
        };
        turn = compose_transform2d(turn, mirror);
    }
    let moved = |stored: f32, by: f32| {
        if stored.is_finite() {
            normalize_f32(stored - by)
        } else {
            0.0
        }
    };
    Written {
        transform: Transform2D {
            m02: moved(t.m02, turn.m02),
            m12: moved(t.m12, turn.m12),
            ..Transform2D::identity()
        },
        rotation,
        flips,
    }
}
