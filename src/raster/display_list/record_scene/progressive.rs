//! Progressive blur recording helpers (scene-space axis extraction and diagnostics).

use crate::error::DesignResult;
use crate::ir::{EffectKind, NodeRecord, ProgressiveBlur};

use super::super::record_ctx::RecordContext;
use super::super::{BgBlurSpec, PaintCmd, ProgressiveBlurSpec};
use super::NodeFrame;

/// Builds a scene-space [`ProgressiveBlurSpec`] from a node's progressive blur and frame.
pub(super) fn progressive_spec(pb: ProgressiveBlur, frame: NodeFrame) -> ProgressiveBlurSpec {
    let pt = |[ox, oy]: [f32; 2]| {
        let (lx, ly) = (ox * frame.w, oy * frame.h);
        let ts = frame.world_ts;
        [
            ts.m00 * lx + ts.m01 * ly + ts.m02,
            ts.m10 * lx + ts.m11 * ly + ts.m12,
        ]
    };
    let clean = |r: f32| if r.is_finite() { r.max(0.0) } else { 0.0 };
    ProgressiveBlurSpec {
        start_radius: clean(pb.start_radius),
        end_radius: clean(pb.end_radius),
        start: pt(pb.start_offset),
        end: pt(pb.end_offset),
    }
}

/// First visible layer blur (even or progressive) on `node`, returning `(effect_index, max_radius, progressive)`.
pub(super) fn find_layer_blur(
    node: &NodeRecord,
    frame: NodeFrame,
) -> Option<(usize, f32, Option<ProgressiveBlurSpec>)> {
    node.effects
        .iter()
        .enumerate()
        .filter(|(_, e)| e.visible)
        .find_map(|(at, e)| match &e.kind {
            EffectKind::LayerBlur { radius } if radius.is_finite() && *radius > 0.0 => {
                Some((at, *radius, None))
            }
            kind => ProgressiveBlur::of(kind)
                .filter(|pb| !pb.is_background && pb.max_radius() > 0.0)
                .map(|pb| (at, pb.max_radius(), Some(progressive_spec(pb, frame)))),
        })
}

/// Records standalone `PaintCmd::BackgroundBlur` commands together with any progressive side-table entries.
pub(super) fn record_bg_blurs(
    ctx: &mut RecordContext<'_>,
    specs: Vec<BgBlurSpec>,
    progs: Vec<Option<ProgressiveBlurSpec>>,
) -> DesignResult<()> {
    for (spec, prog) in specs.into_iter().zip(progs) {
        let cmd = ctx
            .builder
            .push_cmd(PaintCmd::BackgroundBlur { spec, opacity: 1.0 })?;
        if let Some(prog) = prog {
            ctx.builder.mark_progressive_bg_blur(cmd, 0, prog)?;
        }
    }
    Ok(())
}

/// Attaches progressive side-table entries to the `bg_blurs` slots of an isolated layer command.
pub(super) fn mark_layer_bg_blurs(
    ctx: &mut RecordContext<'_>,
    cmd: usize,
    progs: &[Option<ProgressiveBlurSpec>],
) -> DesignResult<()> {
    for (slot, prog) in progs.iter().enumerate() {
        if let Some(prog) = *prog {
            ctx.builder.mark_progressive_bg_blur(cmd, slot, prog)?;
        }
    }
    Ok(())
}
