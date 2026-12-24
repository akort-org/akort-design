//! 2x supersampling of a whole replay: when it runs, in which slices, and how it steps down.

use super::replay::GpuReplayTarget;
use super::slices::{
    Canvas, FrameLoads, SliceLimits, SlicePlan, bare_frame_bytes, plan_slices, safe_padding,
    smallest_slices, whole_frame_bound,
};
use super::{EXACT_BLUR_SIGMA, GpuWorkTracker, LargeBlurs, MAX_GPU_SLICE_BYTES};
use crate::error::DesignResult;
use crate::ir::CapabilityDiagnostic;
use crate::limits::RequestMemoryBudget;
use crate::raster::display_list::{DisplayList, PaintCmd};
use crate::raster::effects::clamp_effect_sigma;

/// How often a 2x frame that ran out of memory is cut into smaller slices before 1x replaces it.
const MAX_SLICE_RETRIES: u32 = 2;

/// Whether to render at twice the target size and average the result down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SupersamplePlan {
    /// The scale gets no supersampling on the CPU either, so 1x is not a degradation.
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
    loads: Option<FrameLoads>,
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
            canvas: Canvas::of(target, 2),
            budget,
            max_texture_side,
            vram_cap,
            slice_bytes: vram_cap.min(MAX_GPU_SLICE_BYTES),
            retries: MAX_SLICE_RETRIES,
            loads: None,
        }
    }

    pub(super) fn first(&mut self) -> DesignResult<SupersamplePlan> {
        // Twice the scale of the target.
        let scale = self.canvas.eff_scale;
        if !scale.is_finite() || scale <= 0.0 || scale > 4.0 {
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
        // Most frames are far below the budget, so they need no closer look at their layers.
        let fits = self.limits(0).allows_side(side)
            && whole_frame_bound(self.dl, size) <= self.slice_bytes;
        if fits {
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

    /// Slices for half the memory of `failed`, or the smallest that the padding allows; `None` when there are none or enough were tried.
    pub(super) fn smaller(&mut self, failed: &SlicePlan) -> DesignResult<Option<SlicePlan>> {
        let Some(left) = self.retries.checked_sub(1) else {
            return Ok(None);
        };
        self.retries = left;
        let size = self.canvas.size;
        // Halving a budget that the plan did not use up would only repeat the plan.
        let needed = failed.bytes(size, self.loads()?);
        self.slice_bytes = self.slice_bytes.min(needed) / 2;
        if let Some(plan) = self.plan()? {
            return Ok(Some(plan));
        }
        let limits = self.limits(safe_padding(self.dl, &self.canvas));
        let loads = self.loads()?;
        Ok(smallest_slices(size, limits, loads).filter(|plan| plan.bytes(size, loads) < needed))
    }

    /// Commands whose large blurs every slice of `plan` approximates; `None` when nothing but the attempt decides.
    pub(super) fn pyramids(
        &mut self,
        attempt: ReplayAttempt,
        plan: &SlicePlan,
    ) -> DesignResult<Option<Vec<usize>>> {
        if attempt != ReplayAttempt::DoubleExact || plan.slices.len() <= 1 {
            return Ok(None);
        }
        let usable = attempt.work().usable_for_large_blurs();
        Ok(Some(self.loads()?.pyramids(plan, usable)))
    }

    fn plan(&mut self) -> DesignResult<Option<SlicePlan>> {
        let (size, unpadded) = (self.canvas.size, self.limits(0));
        let whole = SlicePlan::whole(size);
        let needed = whole.bytes(size, self.loads()?);
        if unpadded.allows_side(size[0].max(size[1])) && needed <= unpadded.bytes {
            return Ok(Some(whole));
        }
        let limits = self.limits(safe_padding(self.dl, &self.canvas));
        Ok(plan_slices(size, limits, self.loads()?))
    }

    fn limits(&self, padding: u32) -> SliceLimits {
        SliceLimits {
            max_texture_side: self.max_texture_side,
            padding,
            bytes: self.slice_bytes,
        }
    }

    fn loads(&mut self) -> DesignResult<&FrameLoads> {
        let loads = match self.loads.take() {
            Some(loads) => loads,
            None => FrameLoads::derive(self.dl, &self.canvas, self.budget)?,
        };
        Ok(self.loads.insert(loads))
    }
}

/// How one replay renders the frame, in the order in which attempts step down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReplayAttempt {
    /// 2x, with blurs approximated only where the work cap leaves no room for them.
    DoubleExact,
    /// 2x, with every large blur approximated by a pyramid.
    DoublePyramid,
    /// 1x, with blurs as in `DoubleExact`.
    Single,
}

impl ReplayAttempt {
    pub(super) fn factor(self) -> u32 {
        match self {
            Self::DoubleExact | Self::DoublePyramid => 2,
            Self::Single => 1,
        }
    }

    /// Counters at the start of the attempt.
    pub(super) fn work(self) -> GpuWorkTracker {
        GpuWorkTracker {
            large_blurs: match self {
                Self::DoubleExact | Self::Single => LargeBlurs::AsWorkAllows,
                Self::DoublePyramid => LargeBlurs::Pyramid,
            },
            ..GpuWorkTracker::default()
        }
    }

    /// The attempt that follows one that exceeded `limit`; pyramids save only texel operations.
    pub(super) fn after_limit(self, limit: &str, dl: &DisplayList, canvas: &Canvas) -> Self {
        let helps =
            self == Self::DoubleExact && limit == "MAX_GPU_TEXEL_OPS" && has_large_blur(dl, canvas);
        if helps {
            Self::DoublePyramid
        } else {
            Self::Single
        }
    }
}

/// Whether some blur of `dl` can take the pyramid; pass-through layers blur a delta, which cannot.
fn has_large_blur(dl: &DisplayList, canvas: &Canvas) -> bool {
    let large = |radius| clamp_effect_sigma(radius, canvas.eff_scale) > EXACT_BLUR_SIGMA;
    dl.commands.iter().any(|cmd| match cmd {
        PaintCmd::PushIsolatedLayer {
            layer_blur_radius,
            bg_blurs,
            ..
        } => layer_blur_radius.is_some_and(large) || bg_blurs.iter().any(|spec| large(spec.radius)),
        PaintCmd::BackgroundBlur { spec, .. } => large(spec.radius),
        PaintCmd::DropShadow { .. } | PaintCmd::InnerShadow { .. } => {
            canvas.raster_shadow_radius(cmd).is_some_and(large)
        }
        _ => false,
    })
}

/// What replaces a 2x frame that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Step {
    /// The same frame in so many slices.
    Slices(usize),
    Pyramids,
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
        Step::Pyramids => (
            "GpuSupersamplePyramidRetry",
            "retrying at 2x with large blurs approximated by pyramids".to_owned(),
        ),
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
