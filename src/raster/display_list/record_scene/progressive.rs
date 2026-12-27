//! Progressive blur recording helpers (scene-space axis extraction and diagnostics).

use crate::error::DesignResult;
use crate::ir::{EffectKind, NodeRecord, PROGRESSIVE_APPROXIMATED, ProgressiveBlur, Transform2D};

use super::super::record_ctx::RecordContext;
use super::super::record_strokes::is_rect_like_kind;
use super::super::{BgBlurSpec, PaintCmd, ProgressiveBlurSpec};
use super::NodeFrame;

fn is_upright_transform(ts: Transform2D) -> bool {
    ts.m01.abs() <= 1e-4 && ts.m10.abs() <= 1e-4
}

/// Whether a clipping node is an upright rectangle or rounded box (the proven clip geometry).
pub(super) fn is_proven_box_clip(node: &NodeRecord, ts: Transform2D) -> bool {
    is_rect_like_kind(node.kind) && is_upright_transform(ts)
}

/// Runs `f` with `non_box_clip_depth` incremented when `node` clips to a non-rectangular shape.
pub(super) fn with_clip_scope<T>(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    ts: Transform2D,
    f: impl FnOnce(&mut RecordContext<'_>) -> DesignResult<T>,
) -> DesignResult<T> {
    let non_box = node.clips_content && !is_proven_box_clip(node, ts);
    if non_box {
        ctx.non_box_clip_depth += 1;
    }
    let res = f(ctx);
    if non_box {
        ctx.non_box_clip_depth -= 1;
    }
    res
}

/// Reports narrowed `ProgressiveBlurApproximated` diagnostics for cases not proven against Figma.
pub(super) fn report_unproven_progressive(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    frame: NodeFrame,
    is_background: bool,
) -> DesignResult<()> {
    let kind = if is_background { "background" } else { "layer" };
    if !is_upright_transform(frame.world_ts) {
        let msg = format!(
            "progressive {kind} blur on a turned or sheared node is not proven against Figma"
        );
        ctx.emit_diag(PROGRESSIVE_APPROXIMATED, node.id.as_str(), msg)?;
    }
    if ctx.non_box_clip_depth > 0 {
        let msg = format!(
            "progressive {kind} blur under a non-rectangular clip is not proven against Figma"
        );
        ctx.emit_diag(PROGRESSIVE_APPROXIMATED, node.id.as_str(), msg)?;
    } else if is_background && !is_rect_like_kind(node.kind) {
        let msg = "progressive background blur with a non-rectangular outline is not proven against Figma".to_owned();
        ctx.emit_diag(PROGRESSIVE_APPROXIMATED, node.id.as_str(), msg)?;
    }
    Ok(())
}

fn map_offset([ox, oy]: [f32; 2], frame: NodeFrame) -> [f32; 2] {
    let (lx, ly) = (ox * frame.w, oy * frame.h);
    let ts = frame.world_ts;
    [
        ts.m00 * lx + ts.m01 * ly + ts.m02,
        ts.m10 * lx + ts.m11 * ly + ts.m12,
    ]
}

fn is_finite_point([x, y]: [f32; 2]) -> bool {
    x.is_finite() && y.is_finite()
}

/// Reports invalid progressive blur radii and non-finite or zero-length axes for every visible progressive blur on `node`.
pub(super) fn report_invalid_progressive(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    frame: NodeFrame,
) -> DesignResult<()> {
    for (at, effect) in node.effects.iter().enumerate().filter(|(_, e)| e.visible) {
        let Some(pb) = ProgressiveBlur::of(&effect.kind) else {
            continue;
        };
        let kind = if pb.is_background {
            "background"
        } else {
            "layer"
        };
        let num = at + 1;
        if !pb.start_radius.is_finite()
            || pb.start_radius < 0.0
            || !pb.end_radius.is_finite()
            || pb.end_radius < 0.0
        {
            let msg = format!(
                "effect {num} (progressive {kind} blur) has invalid radius (start={}, end={}); clamped to 0",
                pb.start_radius, pb.end_radius
            );
            ctx.emit_diag("ProgressiveBlurInvalid", node.id.as_str(), msg)?;
        }
        let start = map_offset(pb.start_offset, frame);
        let end = map_offset(pb.end_offset, frame);
        if !is_finite_point(pb.start_offset)
            || !is_finite_point(pb.end_offset)
            || !is_finite_point(start)
            || !is_finite_point(end)
        {
            let msg = format!(
                "effect {num} (progressive {kind} blur) has non-finite axis endpoints; falling back to zero-length axis"
            );
            ctx.emit_diag("ProgressiveBlurInvalid", node.id.as_str(), msg)?;
        } else if pb.max_radius() > 0.0 {
            let dx = f64::from(end[0]) - f64::from(start[0]);
            let dy = f64::from(end[1]) - f64::from(start[1]);
            if dx * dx + dy * dy <= 1e-12 {
                let msg = format!(
                    "effect {num} (progressive {kind} blur) has a zero-length axis; using constant start radius"
                );
                ctx.emit_diag("ProgressiveBlurInvalid", node.id.as_str(), msg)?;
            }
        }
    }
    Ok(())
}

/// Builds a scene-space [`ProgressiveBlurSpec`] from a node's progressive blur and frame.
pub(super) fn progressive_spec(pb: ProgressiveBlur, frame: NodeFrame) -> ProgressiveBlurSpec {
    let clean = |r: f32| if r.is_finite() { r.max(0.0) } else { 0.0 };
    let start_raw = map_offset(pb.start_offset, frame);
    let end_raw = map_offset(pb.end_offset, frame);
    let (start, end) = if is_finite_point(pb.start_offset)
        && is_finite_point(pb.end_offset)
        && is_finite_point(start_raw)
        && is_finite_point(end_raw)
    {
        (start_raw, end_raw)
    } else {
        ([0.0, 0.0], [0.0, 0.0])
    };
    ProgressiveBlurSpec {
        start_radius: clean(pb.start_radius),
        end_radius: clean(pb.end_radius),
        start,
        end,
    }
}

/// First visible layer blur (even or progressive) on `node`, reporting invalid progressive specs and any skipped progressive layer blurs.
pub(super) fn find_layer_blur(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    frame: NodeFrame,
) -> DesignResult<Option<(usize, f32, Option<ProgressiveBlurSpec>)>> {
    report_invalid_progressive(ctx, node, frame)?;
    let mut first = None;
    for (at, e) in node.effects.iter().enumerate().filter(|(_, e)| e.visible) {
        let found = match &e.kind {
            EffectKind::LayerBlur { radius } if radius.is_finite() && *radius > 0.0 => {
                Some((at, *radius, None))
            }
            kind => ProgressiveBlur::of(kind)
                .filter(|pb| !pb.is_background && pb.max_radius() > 0.0)
                .map(|pb| (at, pb.max_radius(), Some(progressive_spec(pb, frame)))),
        };
        if let Some(entry) = found {
            if first.is_none() {
                first = Some(entry);
            } else if entry.2.is_some() {
                let msg = format!(
                    "effect {} (progressive layer blur) is skipped because only the first layer blur on a node is drawn",
                    at + 1
                );
                ctx.emit_diag("UndrawnEffect", node.id.as_str(), msg)?;
            }
        }
    }
    Ok(first)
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
