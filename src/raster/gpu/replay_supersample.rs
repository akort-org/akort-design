//! 2x supersampling of a whole replay: when it runs and how it steps down.

use super::EXACT_BLUR_SIGMA;
use super::device::{PoolTextureFormat, TextureKey};
use super::pipelines::MSAA_SAMPLES;
use crate::ir::CapabilityDiagnostic;
use crate::raster::display_list::{DisplayList, PaintCmd};
use crate::raster::effects::clamp_effect_sigma;

/// Whether to render at twice the target size and average the result down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SupersamplePlan {
    /// The scale gets no supersampling on the CPU either, so 1x is not a degradation.
    Inactive,
    Active,
    Refused {
        limit: &'static str,
        actual: u64,
        max: u64,
    },
}

/// Ignores current VRAM usage, because the idle pool and the image cache are reclaimable.
pub(super) fn plan_supersample(
    eff_scale: f32,
    [width, height]: [u32; 2],
    max_dimension: u32,
    vram_cap: u64,
) -> SupersamplePlan {
    if !eff_scale.is_finite() || eff_scale <= 0.0 || eff_scale > 2.0 {
        return SupersamplePlan::Inactive;
    }
    let (side, max) = (u64::from(width.max(height)) * 2, u64::from(max_dimension));
    if side > max {
        return SupersamplePlan::Refused {
            limit: "MAX_GPU_TEXTURE_DIMENSION",
            actual: side,
            max,
        };
    }
    let bytes = |[width, height]: [u32; 2], format, sample_count| {
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let key = TextureKey {
            width,
            height,
            format,
            sample_count,
            usage,
        };
        key.byte_size().unwrap_or(u64::MAX)
    };
    // Cannot overflow, because the doubled sides fit the device limit.
    let (ss_size, rgba) = ([width * 2, height * 2], PoolTextureFormat::Rgba8Unorm);
    let actual = bytes(ss_size, rgba, MSAA_SAMPLES)
        .saturating_add(bytes(ss_size, rgba, 1))
        .saturating_add(bytes(
            ss_size,
            PoolTextureFormat::Depth24PlusStencil8,
            MSAA_SAMPLES,
        ))
        .saturating_add(bytes([width, height], rgba, 1));
    if actual > vram_cap {
        return SupersamplePlan::Refused {
            limit: "MAX_GPU_VRAM_BYTES",
            actual,
            max: vram_cap,
        };
    }
    SupersamplePlan::Active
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

    /// The attempt that follows one that exceeded `limit`; pyramids save only texel operations.
    pub(super) fn after_limit(self, limit: &str, dl: &DisplayList, eff_scale: f32) -> Self {
        let helps = self == Self::DoubleExact
            && limit == "MAX_GPU_TEXEL_OPS"
            && has_large_blur(dl, eff_scale * self.factor() as f32);
        if helps {
            Self::DoublePyramid
        } else {
            Self::Single
        }
    }
}

/// Whether some blur of `dl` can take the pyramid; pass-through layers blur a delta, which cannot.
fn has_large_blur(dl: &DisplayList, eff_scale: f32) -> bool {
    let large = |radius| clamp_effect_sigma(radius, eff_scale) > EXACT_BLUR_SIGMA;
    dl.commands.iter().any(|cmd| match cmd {
        PaintCmd::PushIsolatedLayer {
            layer_blur_radius,
            bg_blurs,
            ..
        } => layer_blur_radius.is_some_and(large) || bg_blurs.iter().any(|spec| large(spec.radius)),
        PaintCmd::BackgroundBlur { spec, .. } => large(spec.radius),
        PaintCmd::DropShadow { radius, .. } | PaintCmd::InnerShadow { radius, .. } => {
            large(*radius)
        }
        _ => false,
    })
}

/// Reports that a 2x frame exceeded `limit` and that `next` replaces it.
pub(super) fn step_down_diagnostic(
    next: ReplayAttempt,
    limit: &str,
    actual: u64,
    max: u64,
) -> CapabilityDiagnostic {
    let (code, action) = match next {
        ReplayAttempt::Single => ("GpuSupersampleFallback", "falling back to 1x rendering"),
        ReplayAttempt::DoubleExact | ReplayAttempt::DoublePyramid => (
            "GpuSupersamplePyramidRetry",
            "retrying at 2x with large blurs approximated by pyramids",
        ),
    };
    CapabilityDiagnostic {
        code: code.to_owned(),
        node_id: None,
        message: format!("2x supersampling exceeded {limit} ({actual} > {max}); {action}"),
    }
}

/// Reports that the adapter had less memory than the VRAM budget allows, so that 1x replaces the 2x frame.
pub(super) fn out_of_memory_diagnostic(reason: &str) -> CapabilityDiagnostic {
    CapabilityDiagnostic {
        code: "GpuSupersampleFallback".to_owned(),
        node_id: None,
        message: format!("2x supersampling failed ({reason}); falling back to 1x rendering"),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "replay_supersample_tests.rs"]
mod tests;
