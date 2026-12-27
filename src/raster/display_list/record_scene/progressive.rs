//! Progressive blur recording helpers (scene-space axis extraction and diagnostics).

use crate::ir::{EffectKind, NodeRecord, ProgressiveBlur};

use super::super::ProgressiveBlurSpec;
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
