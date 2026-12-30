//! Background blurs, which show wherever their node paints anything: in its outline if it has a fill, else under its strokes, its children or its letters.

use crate::error::DesignResult;
use crate::ir::{
    BlendMode, EffectKind, GlassEffect, NodeId, NodeKind, NodeRecord, OccurrenceId, Paint,
    PaintKind, ProgressiveBlur, Transform2D, has_visible_glass,
};
use crate::raster::effects::is_upright_glass;
use crate::raster::exact::glass::GlassParams;
use crate::raster::raster_shadow::is_exact_radius;

use super::super::record_ctx::RecordContext;
use super::super::record_fills::is_visible_paint;
use super::super::record_silhouette::{SilhouetteUse, box_of_silhouette, record_silhouette};
use super::super::record_strokes::is_rect_like_kind;
use super::super::{
    BgBlurSpec, EffectSource, GlassSpec, PaintCmd, PathData, PathFillRule, PathId,
    ProgressiveBlurSpec,
};
use super::child_boxes::scene_box;
use super::progressive::{progressive_spec, report_unproven_progressive};
use super::shadows::{has_visible_fill, report_gaussian};
use super::{NodeFrame, ShapePath, is_rect};

/// Each background blur (even or progressive) that shows, with its effect index and max radius.
pub(super) fn visible_background_blurs(
    node: &NodeRecord,
) -> impl Iterator<Item = (usize, f32, Option<ProgressiveBlur>)> + '_ {
    let effects = node.effects.iter().enumerate();
    effects
        .filter(|(_, e)| e.visible)
        .filter_map(|(at, e)| match &e.kind {
            EffectKind::BackgroundBlur { radius } if radius.is_finite() && *radius > 0.0 => {
                Some((at, *radius, None))
            }
            kind => ProgressiveBlur::of(kind)
                .filter(|pb| pb.is_background && pb.max_radius() > 0.0)
                .map(|pb| (at, pb.max_radius(), Some(pb))),
        })
}

/// Whether a blur shows in what the node paints rather than in its outline.
fn shows_in_content(node: &NodeRecord) -> bool {
    let is_outline = !matches!(
        node.kind,
        NodeKind::Text | NodeKind::TextPath | NodeKind::Icon
    );
    !(is_outline && has_visible_fill(node))
}

/// Whether Figma draws a glass of this node straight onto the canvas, as it does with a rectangle in plain colours. Open: the one gradient that is known (`gf-clear` in `N4-glass`) ends clear.
fn is_plain_rect(node: &NodeRecord) -> bool {
    let is_gradient = |fill: &Paint| {
        matches!(
            fill.kind,
            PaintKind::GradientLinear { .. }
                | PaintKind::GradientRadial { .. }
                | PaintKind::GradientAngular { .. }
                | PaintKind::GradientDiamond { .. }
        )
    };
    let mut fills = node.fills.iter().filter(|fill| is_visible_paint(fill));
    is_rect_like_kind(node.kind) && !fills.any(is_gradient)
}

/// The blurs of a node, before its content is known; [`settle_content_blurs`] completes those that show in it, whose path is empty.
pub(super) fn collect_background_blurs(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    shape: &mut ShapePath,
    frame: NodeFrame,
) -> DesignResult<(Vec<BgBlurSpec>, Vec<Option<ProgressiveBlurSpec>>)> {
    if visible_background_blurs(node).next().is_none() {
        return Ok((Vec::new(), Vec::new()));
    }
    let transform = frame.world_ts;
    let outline = if shows_in_content(node) {
        let nothing = ctx.builder.push_path(PathData::empty())?;
        Some((nothing, PathFillRule::NonZero))
    } else {
        shape.recorded(ctx)?
    };
    let Some((path, fill_rule)) = outline else {
        return Ok((Vec::new(), Vec::new()));
    };
    for (effect, radius, prog) in visible_background_blurs(node) {
        if prog.is_some() {
            report_unproven_progressive(ctx, node, frame, true)?;
            continue;
        }
        if !is_exact_radius(radius) {
            report_gaussian(ctx, node, effect)?;
        }
    }
    let mut specs = Vec::new();
    let mut progs = Vec::new();
    for (_, radius, prog) in visible_background_blurs(node) {
        specs.push(BgBlurSpec {
            path,
            fill_rule,
            transform,
            radius,
            is_rect: is_plain_rect(node) && is_upright_glass(transform),
            is_in_round_clip: false,
            clip_shadow: None,
            cut: None,
            ink: None,
        });
        progs.push(prog.map(|pb| progressive_spec(pb, frame)));
    }
    Ok((specs, progs))
}

/// Whether a silhouette is a single upright rectangle, behind which Figma blurs as behind a filled one.
fn is_one_rect(ctx: &RecordContext<'_>, silhouette: EffectSource) -> bool {
    match silhouette {
        EffectSource::Path {
            path, transform, ..
        } => is_upright_glass(transform) && ctx.builder.path(path).is_some_and(is_rect),
        _ => false,
    }
}

/// Says of the blurs from the command `start` on that a clip to round corners cuts what lies there.
///
/// Read from Figma's cell `ga-clip-20` in `G1-glass-alpha`: a clip that cuts nothing does not count.
pub(super) fn mark_in_round_clip(
    ctx: &mut RecordContext<'_>,
    (node, frame): (&NodeRecord, NodeFrame),
    start: usize,
) {
    let shadow = drop_shadow_box(node, frame);
    for command in ctx.builder.commands.iter_mut().skip(start) {
        for blur in blurs_of(command) {
            blur.is_in_round_clip = true;
            blur.clip_shadow = joined(blur.clip_shadow, shadow);
        }
    }
}

fn joined(one: Option<[f32; 4]>, other: Option<[f32; 4]>) -> Option<[f32; 4]> {
    let (Some(a), Some(b)) = (one, other) else {
        return one.or(other);
    };
    let [x0, y0, x1, y1] = a;
    Some([x0.min(b[0]), y0.min(b[1]), x1.max(b[2]), y1.max(b[3])])
}

/// The box in the scene of all that the drop shadows of a frame paint.
fn drop_shadow_box(node: &NodeRecord, frame: NodeFrame) -> Option<[f32; 4]> {
    let effects = node.effects.iter().filter(|effect| effect.visible);
    let boxes = effects.filter_map(|effect| match effect.kind {
        EffectKind::DropShadow {
            color,
            offset_x,
            offset_y,
            radius,
            spread,
            ..
        } if color.a > 0.0 => {
            let reach = radius + spread;
            let (x, y) = (offset_x - reach, offset_y - reach);
            let own = frame.world_ts;
            let ts = Transform2D {
                m02: own.m00 * x + own.m01 * y + own.m02,
                m12: own.m10 * x + own.m11 * y + own.m12,
                ..own
            };
            let sides = [frame.w, frame.h].map(|side| side + 2.0 * reach);
            (sides[0] > 0.0 && sides[1] > 0.0).then(|| scene_box(&ts, sides[0], sides[1]))
        }
        _ => None,
    });
    boxes.fold(None, |all, one| joined(all, Some(one)))
}

/// The blurs that a command shows below what follows it.
fn blurs_of(command: &mut PaintCmd) -> &mut [BgBlurSpec] {
    match command {
        PaintCmd::BackgroundBlur { spec, .. } => std::slice::from_mut(spec),
        PaintCmd::PushIsolatedLayer { bg_blurs, .. } => bg_blurs,
        _ => &mut [],
    }
}

/// The box that a blur reads around what a node shows in, and the box of that if it is another one.
///
/// A text blurs all of its layout box. Open: no golden shows letters that leave it, so the box holds them as well.
fn blur_boxes(
    node: &NodeRecord,
    frame: NodeFrame,
    shown: [f32; 4],
) -> ([f32; 4], Option<[f32; 4]>) {
    if !matches!(node.kind, NodeKind::Text | NodeKind::TextPath) {
        return (shown, None);
    }
    let [x0, y0, x1, y1] = scene_box(&frame.world_ts, frame.w, frame.h);
    let whole = [
        x0.min(shown[0]),
        y0.min(shown[1]),
        x1.max(shown[2]),
        y1.max(shown[3]),
    ];
    (whole, Some(shown))
}

/// Lets the blurs of a node, whose commands begin at `start`, show in what these paint, and read only the box of that.
pub(super) fn settle_content_blurs(
    ctx: &mut RecordContext<'_>,
    (node, frame): (&NodeRecord, NodeFrame),
    start: usize,
) -> DesignResult<()> {
    if visible_background_blurs(node).next().is_none() || !shows_in_content(node) {
        return Ok(());
    }
    let own: Option<PathId> = ctx
        .builder
        .commands
        .iter_mut()
        .skip(start)
        .find_map(|command| blurs_of(command).first().map(|blur| blur.path));
    let content = start..ctx.builder.commands.len();
    let Some(cut) = record_silhouette(ctx, node, None, content, SilhouetteUse::Blur)? else {
        // Its path stays empty, and so nothing shows.
        return Ok(());
    };
    let Some(shown) = box_of_silhouette(&ctx.builder, cut) else {
        return Ok(());
    };
    let (whole, ink) = blur_boxes(node, frame, shown);
    let is_rect = is_one_rect(ctx, cut);
    let path = ctx.builder.push_path(PathData::rect(whole))?;
    for command in ctx.builder.commands.iter_mut().skip(start) {
        for blur in blurs_of(command)
            .iter_mut()
            .filter(|blur| Some(blur.path) == own)
        {
            *blur = BgBlurSpec {
                path,
                fill_rule: PathFillRule::NonZero,
                transform: Transform2D::identity(),
                is_rect,
                cut: Some(cut),
                ink,
                ..*blur
            };
        }
    }
    Ok(())
}

/// Collects Figma `GLASS` effects on `node` into [`GlassSpec`] commands.
pub(super) fn collect_glass_effects(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    children: &[(OccurrenceId, NodeId)],
    shape: &mut ShapePath,
    frame: NodeFrame,
) -> DesignResult<Vec<GlassSpec>> {
    // A kind that draws no glass is reported by `report_undrawn_glass`.
    if !node.kind.draws_glass() || !has_visible_glass(&node.effects) {
        return Ok(Vec::new());
    }
    let outline = if node.kind == NodeKind::BooleanOperation {
        super::super::record_boolean::boolean_outline_path(
            ctx,
            node,
            children,
            frame.world_ts,
            frame.abs_origin,
            frame.w,
            frame.h,
        )?
    } else {
        shape.recorded(ctx)?
    };
    let Some((path, fill_rule)) = outline else {
        return Ok(Vec::new());
    };
    let is_rounded_box = is_rect_like_kind(node.kind);
    let radii = node.corner_radii;
    let corner_radii = [
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    ];
    let mut specs = Vec::new();
    for (effect_idx, effect) in node.effects.iter().enumerate() {
        if !effect.visible {
            continue;
        }
        let EffectKind::Exotic { kind, raw } = &effect.kind else {
            continue;
        };
        if kind != "GLASS" {
            continue;
        }
        let Some(decoded) = ctx.decode_glass(raw)? else {
            ctx.emit_diag(
                "UnsupportedEffectDiagnostic",
                node.id.as_str(),
                "unsupported glass effect skipped during rasterization".to_owned(),
            )?;
            continue;
        };
        for field in decoded.defaulted_fields {
            ctx.emit_diag(
                "GlassFieldDefaulted",
                node.id.as_str(),
                format!(
                    "effect {} (glass) had malformed field `{field}`; replaced with default",
                    effect_idx + 1
                ),
            )?;
        }
        let glass = decoded.effect;
        let params = GlassParams {
            size: [frame.w, frame.h],
            corner_radii,
            depth: glass.depth,
            refraction: glass.refraction,
            dispersion: glass.dispersion,
            light: glass.light,
            angle_deg: glass.angle_deg,
            frost: glass.frost,
            bevel: glass.bevel,
            reflection: glass.reflection,
        };
        if let Some(reason) = params.clamped_limit_reason() {
            ctx.emit_diag("GlassLimitClamped", node.id.as_str(), reason)?;
        }
        report_glass_approximations(
            ctx,
            node,
            frame,
            effect_idx,
            effect.blend_mode,
            glass,
            params,
        )?;
        specs.push(GlassSpec {
            path,
            fill_rule,
            transform: frame.world_ts,
            params,
            is_rounded_box,
        });
    }
    Ok(specs)
}

/// Emits narrowed diagnostics for GLASS cases read from a single cell or not yet proven against Figma.
#[allow(clippy::too_many_arguments)]
fn report_glass_approximations(
    ctx: &mut RecordContext<'_>,
    node: &NodeRecord,
    frame: NodeFrame,
    effect_idx: usize,
    effect_blend_mode: BlendMode,
    glass: GlassEffect,
    params: GlassParams,
) -> DesignResult<()> {
    let at = effect_idx + 1;
    let id = node.id.as_str();
    let code = "GlassEffectApproximated";
    if glass.bevel > 0.0 && glass.light > 0.0 {
        ctx.emit_diag(
            code,
            id,
            format!(
                "effect {at} (glass) has bevelSize > 0 with specular light; its bevel rim highlight was fitted on one reference cell (gl5-bevel-light)"
            ),
        )?;
    }
    if glass.reflection > 0.0 {
        ctx.emit_diag(
            code,
            id,
            format!(
                "effect {at} (glass) has reflectionDistance > 0; its radial blend was read from one reference cell (gv-reflect) and out-of-tile reads remain open"
            ),
        )?;
    }
    let has_negative = [
        glass.depth,
        glass.refraction,
        glass.dispersion,
        glass.frost,
        glass.bevel,
        glass.reflection,
    ]
    .iter()
    .any(|&v| v < 0.0);
    if has_negative {
        ctx.emit_diag(
            code,
            id,
            format!("effect {at} (glass) has a negative intensity or radius, which is unverified against Figma"),
        )?;
    }
    let ts = frame.world_ts;
    let [a, b, c, d] = [ts.m00, ts.m01, ts.m10, ts.m11].map(f64::from);
    let size = a.hypot(c);
    let slack = size * 1e-4;
    let rigid = size > 0.0
        && size.is_finite()
        && ((a - d).abs().max((b + c).abs()) <= slack || (a + d).abs().max((b - c).abs()) <= slack);
    if !rigid {
        ctx.emit_diag(
            code,
            id,
            format!(
                "effect {at} (glass) has a skewed or non-uniformly scaled transform, which is unverified against Figma"
            ),
        )?;
    }
    if !is_rect_like_kind(node.kind) {
        if glass.bevel > 0.0 && glass.light <= 0.0 {
            ctx.emit_diag(
                code,
                id,
                format!(
                    "effect {at} (glass) on a non-rounded-box outline has bevelSize > 0; its height-field bevel profile was fitted on one reference cell (gl6-el-bevel10)"
                ),
            )?;
        }
    } else if node.corner_smoothing > 1e-4 {
        ctx.emit_diag(
            code,
            id,
            format!(
                "effect {at} (glass) is on a smooth-corner box; its SDF and normal are approximated as circular corners"
            ),
        )?;
    }
    let refr_reach =
        f64::from(params.effective_depth()) * f64::from(params.safe_refraction().abs());
    if refr_reach > 9.0 + 1e-4 && refr_reach < 10.0 - 1e-4 {
        ctx.emit_diag(
            code,
            id,
            format!(
                "effect {at} (glass) has refraction reach {refr_reach:.2}px inside the unverified 256/512 lattice switch interval (9..10px)"
            ),
        )?;
    }
    if !matches!(node.blend_mode, BlendMode::Normal | BlendMode::PassThrough) {
        ctx.emit_diag(
            code,
            id,
            format!(
                "effect {at} (glass) on a layer with blend mode {:?} is unverified against Figma",
                node.blend_mode
            ),
        )?;
    }
    if effect_blend_mode != BlendMode::Normal {
        ctx.emit_diag(
            code,
            id,
            format!(
                "effect {at} (glass) has blend mode {:?}; non-normal glass effect blend modes are drawn as Normal",
                effect_blend_mode
            ),
        )?;
    }
    Ok(())
}

/// Emits `PaintCmd::Glass` commands for each collected glass effect.
pub(super) fn record_glass_effects(
    ctx: &mut RecordContext<'_>,
    glasses: Vec<GlassSpec>,
) -> DesignResult<()> {
    for spec in glasses {
        ctx.builder
            .push_cmd(PaintCmd::Glass { spec, opacity: 1.0 })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
