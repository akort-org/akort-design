//! 2x supersampling of a whole replay: when it runs, in which slices, and how it steps down.

use super::replay::GpuReplayTarget;
use super::slices::{
    Canvas, ForcedSlices, Frames, SliceLimits, SlicePlan, Slicer, bare_frame_bytes,
    whole_frame_bound,
};
use super::{MAX_GPU_SLICE_BYTES, MAX_WORK_SLICES};
use crate::error::DesignResult;
use crate::ir::CapabilityDiagnostic;
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::DisplayList;

/// How often a 2x frame that ran out of memory is cut into smaller slices before 1x replaces it.
const MAX_SLICE_RETRIES: u32 = 2;
/// Textures that the pool may keep for reuse however little a frame needs, because making room waits for the GPU.
const MIN_POOL_BYTES: u64 = 1024 * 1024 * 1024;

/// Whether to render at twice the target size and average the result down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SupersamplePlan {
    /// The scale is no positive number, so there is nothing to draw.
    Inactive,
    Active(SlicePlan),
    Refused {
        limit: &'static str,
        actual: u64,
        max: u64,
    },
}

/// Cuts one 2x frame into slices, and into smaller ones whenever a replay runs out of memory.
pub(super) struct SlicePlanner<'d> {
    dl: &'d DisplayList,
    canvas: Canvas,
    budget: &'d RequestMemoryBudget,
    max_texture_side: u32,
    vram_cap: u64,
    slice_bytes: u64,
    retries: u32,
    forced: Option<ForcedSlices>,
    frames: Option<Frames>,
}

impl<'d> SlicePlanner<'d> {
    /// Ignores current VRAM usage, because the idle pool and the image cache are reclaimable.
    pub(super) fn new(
        dl: &'d DisplayList,
        target: &GpuReplayTarget,
        budget: &'d RequestMemoryBudget,
        max_texture_side: u32,
        vram_cap: u64,
    ) -> Self {
        Self {
            dl,
            canvas: Canvas::of(target, 2, dl.page_origin),
            budget,
            max_texture_side,
            vram_cap,
            slice_bytes: vram_cap.min(MAX_GPU_SLICE_BYTES),
            retries: MAX_SLICE_RETRIES,
            forced: None,
            frames: None,
        }
    }

    /// Cuts the first plan as `forced` says.
    pub(super) fn forced(mut self, forced: Option<ForcedSlices>) -> Self {
        if let Some(ForcedSlices::Bytes(bytes)) = forced {
            self.slice_bytes = self.slice_bytes.min(bytes);
        }
        self.forced = forced;
        self
    }

    pub(super) fn first(&mut self) -> DesignResult<SupersamplePlan> {
        // Twice the scale of the target.
        let scale = self.canvas.eff_scale;
        if !scale.is_finite() || scale <= 0.0 {
            return Ok(SupersamplePlan::Inactive);
        }
        let size = self.canvas.size;
        let (side, longest) = (size[0].max(size[1]), self.max_texture_side);
        let too_long = SupersamplePlan::Refused {
            limit: "MAX_GPU_TEXTURE_DIMENSION",
            actual: u64::from(side),
            max: u64::from(longest),
        };
        // No slices help an output that is itself longer than a texture.
        if side.div_ceil(2) > longest {
            return Ok(too_long);
        }
        if let Some(ForcedSlices::Grid(grid)) = self.forced {
            let limits = self.limits();
            if let Some(plan) = self.slicer()?.forced(grid, limits)? {
                return Ok(SupersamplePlan::Active(plan));
            }
        }
        // Most frames are far below the budget and what the pool may keep, so they need no closer look at their layers.
        let bound = whole_frame_bound(self.dl, size);
        if self.limits().allows_side(side) && bound <= self.least_pool() {
            return Ok(SupersamplePlan::Active(SlicePlan::whole(size)));
        }
        if let Some(plan) = self.plan()? {
            return Ok(SupersamplePlan::Active(plan));
        }
        // No grid fits, so the frame gets its chance as a whole if it is not hopeless.
        let bare = bare_frame_bytes(size);
        Ok(if side > longest {
            too_long
        } else if bare > self.vram_cap {
            SupersamplePlan::Refused {
                limit: "MAX_GPU_VRAM_BYTES",
                actual: bare,
                max: self.vram_cap,
            }
        } else {
            SupersamplePlan::Active(SlicePlan::whole(size))
        })
    }

    /// Slices for half the memory of `failed`, or the smallest that its effects allow; `None` when there are none or enough were tried.
    pub(super) fn smaller(&mut self, failed: &SlicePlan) -> DesignResult<Option<SlicePlan>> {
        let Some(left) = self.retries.checked_sub(1) else {
            return Ok(None);
        };
        self.retries = left;
        // Halving a budget that the plan did not use up would only repeat the plan.
        let needed = match failed.bytes {
            Some(bytes) => bytes,
            None => self.slicer()?.whole_bytes()?,
        };
        self.slice_bytes = self.slice_bytes.min(needed) / 2;
        if let Some(plan) = self.plan()? {
            return Ok(Some(plan));
        }
        let limits = self.limits();
        let smallest = self.slicer()?.smallest(limits)?;
        Ok(smallest.filter(|plan| plan.bytes.is_some_and(|bytes| bytes < needed)))
    }

    /// Slices that share the texel work of `failed`, which exceeded the cap; `None` when they would be too many or need too much memory.
    pub(super) fn lighter(&mut self, failed: &SlicePlan) -> DesignResult<Option<SlicePlan>> {
        let count = failed.slices.len();
        if count > 1 && !failed.splits_work {
            return Ok(Some(SlicePlan {
                splits_work: true,
                ..failed.clone()
            }));
        }
        self.finer(failed)
    }

    /// Twice as many slices as `failed` has, each with caps of its own; `None` as for [`Self::lighter`].
    pub(super) fn finer(&mut self, failed: &SlicePlan) -> DesignResult<Option<SlicePlan>> {
        let count = failed.slices.len();
        let wanted = (2 * count).min(MAX_WORK_SLICES);
        if wanted <= count {
            return Ok(None);
        }
        let (wanted, limits) = (wanted as u32, self.limits());
        let [cw, ch] = self.canvas.size;
        let slicer = self.slicer()?;
        // Try the most balanced 2D grid first so dense rows of effects are split along both axes.
        let mut order: Vec<u32> = (0..=wanted.ilog2()).collect();
        order.sort_by_key(|&h| {
            let (cols, rows) = (1_u64 << h, u64::from(wanted >> h));
            u64::from(cw)
                .div_ceil(cols)
                .max(u64::from(ch).div_ceil(rows))
        });
        for halvings in order {
            let plan = slicer.forced([1 << halvings, wanted >> halvings], limits)?;
            let fits = |plan: &SlicePlan| plan.bytes.is_some_and(|bytes| bytes <= limits.bytes);
            if let Some(plan) = plan.filter(|plan| fits(plan) && plan.slices.len() > count) {
                return Ok(Some(SlicePlan {
                    splits_work: true,
                    ..plan
                }));
            }
        }
        Ok(None)
    }

    /// Bytes that the textures of a frame of `plan` may take together with idle ones, which the adapter may need elsewhere.
    pub(super) fn pool_limit(&self, plan: &SlicePlan) -> u64 {
        let needed = plan
            .bytes
            .unwrap_or_else(|| whole_frame_bound(self.dl, plan.root));
        needed.max(self.least_pool()).min(self.vram_cap)
    }

    /// An adapter that refused a frame has less to spare than [`MIN_POOL_BYTES`].
    fn least_pool(&self) -> u64 {
        MIN_POOL_BYTES.min(self.slice_bytes)
    }

    fn plan(&mut self) -> DesignResult<Option<SlicePlan>> {
        let (size, limits) = (self.canvas.size, self.limits());
        let slicer = self.slicer()?;
        let fits = limits.allows_side(size[0].max(size[1]));
        let bytes = slicer.whole_bytes()?;
        if fits && bytes <= limits.bytes {
            return Ok(Some(SlicePlan {
                bytes: Some(bytes),
                ..SlicePlan::whole(size)
            }));
        }
        slicer.first(limits)
    }

    fn limits(&self) -> SliceLimits {
        SliceLimits {
            max_texture_side: self.max_texture_side,
            bytes: self.slice_bytes,
        }
    }

    fn slicer(&mut self) -> DesignResult<Slicer<'_>> {
        let budget = self.budget;
        let frames = self.frames()?;
        Ok(Slicer { frames, budget })
    }

    /// Those of the list on the 2x canvas, which all slices of an attempt share.
    pub(super) fn frames(&mut self) -> DesignResult<&Frames> {
        let frames = match self.frames.take() {
            Some(frames) => frames,
            None => Frames::derive(self.dl, &self.canvas, self.budget)?,
        };
        Ok(self.frames.insert(frames))
    }
}

/// How one replay renders the frame, in the order in which attempts step down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReplayAttempt {
    Double,
    Single,
}

impl ReplayAttempt {
    /// Canvas texels along each side of an output pixel.
    pub(super) fn factor(self) -> u32 {
        match self {
            Self::Double => 2,
            Self::Single => 1,
        }
    }
}

/// What replaces a 2x frame that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// The same frame in so many slices.
    Slices(usize),
    Single,
}

/// Why a 2x frame failed at one of our own limits.
pub(super) fn limit_reason(limit: &str, actual: u64, max: u64) -> String {
    format!("exceeded {limit} ({actual} > {max})")
}

/// Why a 2x frame failed whose adapter had less memory than the VRAM budget allows.
pub(super) fn out_of_memory_reason(message: &str) -> String {
    format!("failed ({message})")
}

pub(super) fn step_diagnostic(step: Step, reason: &str) -> CapabilityDiagnostic {
    let (code, action) = match step {
        Step::Slices(count) => ("GpuSliceRetry", format!("retrying at 2x in {count} slices")),
        Step::Single => (
            "GpuSupersampleFallback",
            "falling back to 1x rendering".to_owned(),
        ),
    };
    CapabilityDiagnostic {
        code: code.to_owned(),
        node_id: None,
        message: format!("2x supersampling {reason}; {action}"),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "replay_supersample_tests.rs"]
mod tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "plan_memory_tests.rs"]
mod memory_tests;
