pub mod device;
pub mod flatten;
pub mod images;
pub mod pack;
pub mod pipelines;
pub mod readback;
pub mod shaders;

use crate::error::{DesignError, DesignResult};

/// Hard cap on draw calls encoded for one frame.
pub const MAX_GPU_DRAW_CALLS: u64 = 100_000;
/// Hard cap on shaded or copied texels across every pass of one frame.
pub const MAX_GPU_TEXEL_OPS: u64 = 2_000_000_000;
/// Hard cap on vertices produced by flattening one path.
pub const MAX_FLATTEN_VERTICES_PER_PATH: usize = 250_000;
/// Hard cap on triangles produced by flattening one path.
pub const MAX_FLATTEN_TRIANGLES_PER_PATH: usize = 83_333;
/// Hard cap on flattened vertices across one frame.
pub const MAX_FLATTEN_VERTICES_PER_FRAME: usize = 4_000_000;
/// Default VRAM budget for native targets (1024 MiB).
pub const NATIVE_VRAM_BUDGET_BYTES: u64 = 1024 * 1024 * 1024;
/// Default VRAM budget for wasm32 targets (256 MiB).
pub const WASM_VRAM_BUDGET_BYTES: u64 = 256 * 1024 * 1024;

/// Per-frame GPU work counters; callers must charge strictly before encoding the work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuWorkTracker {
    draw_calls: u64,
    texel_ops: u64,
    max_draw_calls: u64,
    max_texel_ops: u64,
}

impl Default for GpuWorkTracker {
    fn default() -> Self {
        Self::with_caps(MAX_GPU_DRAW_CALLS, MAX_GPU_TEXEL_OPS)
    }
}

impl GpuWorkTracker {
    pub fn with_caps(max_draw_calls: u64, max_texel_ops: u64) -> Self {
        Self {
            draw_calls: 0,
            texel_ops: 0,
            max_draw_calls,
            max_texel_ops,
        }
    }

    pub fn draw_calls(&self) -> u64 {
        self.draw_calls
    }

    pub fn texel_ops(&self) -> u64 {
        self.texel_ops
    }

    pub fn max_draw_calls(&self) -> u64 {
        self.max_draw_calls
    }

    pub fn max_texel_ops(&self) -> u64 {
        self.max_texel_ops
    }

    pub fn charge_draw_calls(&mut self, n: u64) -> DesignResult<()> {
        self.charge(n, 0)
    }

    pub fn charge_texel_ops(&mut self, n: u64) -> DesignResult<()> {
        self.charge(0, n)
    }

    /// Charges both counters or neither: any rejection leaves the tracker unchanged.
    pub fn charge(&mut self, draws: u64, texels: u64) -> DesignResult<()> {
        let draw_calls = checked_total(
            self.draw_calls,
            draws,
            self.max_draw_calls,
            "MAX_GPU_DRAW_CALLS",
        )?;
        let texel_ops = checked_total(
            self.texel_ops,
            texels,
            self.max_texel_ops,
            "MAX_GPU_TEXEL_OPS",
        )?;
        self.draw_calls = draw_calls;
        self.texel_ops = texel_ops;
        Ok(())
    }
}

fn checked_total(current: u64, added: u64, max: u64, limit: &'static str) -> DesignResult<u64> {
    match current.checked_add(added) {
        Some(total) if total <= max => Ok(total),
        attempted => Err(DesignError::LimitExceeded {
            limit,
            actual: attempted.unwrap_or(u64::MAX),
            max,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_limit(result: DesignResult<()>, name: &str, attempted: u64, cap: u64) {
        match result {
            Err(DesignError::LimitExceeded { limit, actual, max }) => {
                assert_eq!((limit, actual, max), (name, attempted, cap));
            }
            other => panic!("expected LimitExceeded for {name}, got {other:?}"),
        }
    }

    #[test]
    fn default_tracker_uses_the_published_caps() {
        let tracker = GpuWorkTracker::default();
        assert_eq!(tracker.max_draw_calls(), MAX_GPU_DRAW_CALLS);
        assert_eq!(tracker.max_texel_ops(), MAX_GPU_TEXEL_OPS);
        assert_eq!((tracker.draw_calls(), tracker.texel_ops()), (0, 0));
    }

    #[test]
    fn exact_cap_is_accepted_and_one_more_is_rejected_unchanged() {
        let mut tracker = GpuWorkTracker::with_caps(10, 100);
        tracker.charge_draw_calls(4).unwrap();
        tracker.charge_draw_calls(6).unwrap();
        tracker.charge_texel_ops(100).unwrap();
        let at_cap = tracker.clone();
        assert_eq!((at_cap.draw_calls(), at_cap.texel_ops()), (10, 100));

        assert_limit(tracker.charge_draw_calls(1), "MAX_GPU_DRAW_CALLS", 11, 10);
        assert_limit(tracker.charge_texel_ops(1), "MAX_GPU_TEXEL_OPS", 101, 100);
        assert_eq!(tracker, at_cap);
        tracker.charge(0, 0).unwrap();
    }

    #[test]
    fn overflow_is_rejected_unchanged_even_with_an_unbounded_cap() {
        let mut tracker = GpuWorkTracker::with_caps(u64::MAX, u64::MAX);
        tracker.charge(1, 1).unwrap();
        let before = tracker.clone();
        assert_limit(
            tracker.charge_draw_calls(u64::MAX),
            "MAX_GPU_DRAW_CALLS",
            u64::MAX,
            u64::MAX,
        );
        assert_limit(
            tracker.charge_texel_ops(u64::MAX),
            "MAX_GPU_TEXEL_OPS",
            u64::MAX,
            u64::MAX,
        );
        assert_eq!(tracker, before);
    }

    #[test]
    fn combined_charge_is_all_or_nothing() {
        let mut tracker = GpuWorkTracker::with_caps(10, 100);
        tracker.charge(3, 30).unwrap();
        let before = tracker.clone();
        assert_limit(tracker.charge(1, 71), "MAX_GPU_TEXEL_OPS", 101, 100);
        assert_eq!(tracker, before);
        assert_limit(tracker.charge(8, 1), "MAX_GPU_DRAW_CALLS", 11, 10);
        assert_eq!(tracker, before);
        tracker.charge(7, 70).unwrap();
        assert_eq!((tracker.draw_calls(), tracker.texel_ops()), (10, 100));
    }
}
