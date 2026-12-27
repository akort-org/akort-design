//! Scene-space specification of a progressive layer or background blur in a display list.

/// Scene-space specification of a progressive layer or background blur.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProgressiveBlurSpec {
    pub start_radius: f32,
    pub end_radius: f32,
    /// Gradient start point in scene units.
    pub start: [f32; 2],
    /// Gradient end point in scene units.
    pub end: [f32; 2],
}

impl ProgressiveBlurSpec {
    pub fn max_radius(self) -> f32 {
        let clean = |r: f32| if r.is_finite() { r.max(0.0) } else { 0.0 };
        clean(self.start_radius).max(clean(self.end_radius))
    }

    /// L1 directional factor `(|dx| + |dy|) / L` in `[1, sqrt(2)]`, or `1` if the axis is degenerate.
    pub fn s_theta(self) -> f64 {
        let dx = f64::from(self.end[0]) - f64::from(self.start[0]);
        let dy = f64::from(self.end[1]) - f64::from(self.start[1]);
        let len = dx.hypot(dy);
        if !len.is_finite() || len <= 1e-12 {
            1.0
        } else {
            (dx.abs() + dy.abs()) / len
        }
    }
}
