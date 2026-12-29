//! Verification and planning for live `SetOpacity` and `SetFill` patches.

use std::collections::BTreeMap;

use crate::ir::{
    AkDesignDocument, BindingField, BindingKeyTarget, ColorRgba, NodeKind, NodeRecord,
    OccurrenceId, Paint, PaintKind, PaintKindDetails, ResolvedStyleSnapshot, ResolvedView,
    binding_covers_field, binding_key, effective_binding, normalize_f32,
};
use crate::raster::shadow_box::{Extent, path_box};
use crate::scene::tree::is_stroke_style_key;
use crate::variables::resolve::bound_paint_slot;

use super::super::record_fills::is_visible_paint;
use super::super::{DisplayList, PaintCmd, ResolvedPaint};
use super::{
    PatchPlan, RebuildReason, VerifiedTarget, fallback_binding_keys, list_crop_rect,
    pad_and_clamp_dirty, proven_fill_only_bounds, union_bounds_f64,
};

const OPACITY_ONE_EPS: f32 = 1e-4;

pub(super) fn plan_opacity(
    list: &DisplayList,
    resolved: &ResolvedView,
    ctx: &VerifiedTarget<'_>,
    new_opacity: f32,
) -> Result<PatchPlan, RebuildReason> {
    let target_row = &list.nodes()[ctx.target_idx];
    if is_opacity_bound(
        ctx.raw_target,
        &ctx.target_occ.node,
        &target_row.occurrence_id,
        resolved,
    ) {
        return Err(RebuildReason::BoundToToken);
    }
    let old_opacity = ctx.target_occ.node.opacity;
    if ctx.raw_target.opacity.to_bits() != old_opacity.to_bits() {
        return Err(RebuildReason::UnprovenNode);
    }
    let detail_opacity = normalize_f32(new_opacity);
    if !is_faded_layer_opacity(old_opacity) || !is_faded_layer_opacity(detail_opacity) {
        return Err(RebuildReason::StructureChanges);
    }
    let old_clamped = old_opacity.clamp(0.0, 1.0);
    let new_clamped = detail_opacity.clamp(0.0, 1.0);

    let start = target_row.commands.start as usize;
    let end = target_row.commands.end as usize;
    if end < start + 4 {
        return Err(RebuildReason::StructureChanges);
    }
    let layer_cmd = start + 1;
    let close_cmd = end - 2;
    let matches_layer = match (&list.commands[layer_cmd], &list.commands[close_cmd]) {
        (
            PaintCmd::PushIsolatedLayer {
                opacity,
                layer_blur_radius: None,
                bg_blurs,
                ..
            },
            PaintCmd::PopIsolatedLayer,
        ) if bg_blurs.is_empty() && opacity.to_bits() == old_clamped.to_bits() => true,
        (PaintCmd::PushPassThroughLayer { opacity, .. }, PaintCmd::PopPassThroughLayer)
            if opacity.to_bits() == old_clamped.to_bits() =>
        {
            true
        }
        _ => false,
    };
    if !matches_layer || !layer_wraps_range(&list.commands, layer_cmd, close_cmd) {
        return Err(RebuildReason::StructureChanges);
    }
    if let Some(detail) = list.node_details().get(ctx.target_idx)
        && detail.opacity.to_bits() != old_opacity.to_bits()
    {
        return Err(RebuildReason::UnprovenNode);
    }

    let crop = list_crop_rect(list);
    let dirty = match proven_fill_only_bounds(list, start..end) {
        Some(Some(ink)) => pad_and_clamp_dirty(ink, crop),
        Some(None) => [crop[0], crop[1], crop[0], crop[1]],
        None => crop,
    };

    Ok(PatchPlan::Opacity {
        row_index: ctx.target_idx,
        layer_cmd,
        new_opacity: new_clamped,
        detail_opacity,
        dirty,
    })
}

pub(super) fn plan_fill(
    list: &DisplayList,
    doc: &AkDesignDocument,
    resolved: &ResolvedView,
    ctx: &VerifiedTarget<'_>,
    index: usize,
    raw_color: ColorRgba,
) -> Result<PatchPlan, RebuildReason> {
    let target_row = &list.nodes()[ctx.target_idx];
    let eff = &ctx.target_occ.node;
    if !matches!(
        eff.kind,
        NodeKind::Rectangle | NodeKind::RoundedRectangle | NodeKind::Ellipse | NodeKind::Frame
    ) || ctx.raw_target.kind != eff.kind
    {
        return Err(RebuildReason::UnprovenNode);
    }
    if has_shared_fill_style(doc, ctx.raw_target, &target_row.occurrence_id, resolved) {
        return Err(RebuildReason::UnprovenNode);
    }
    if ctx.raw_target.fills.len() != eff.fills.len() {
        return Err(RebuildReason::UnprovenNode);
    }
    let Some(authored_fill) = ctx.raw_target.fills.get(index) else {
        return Err(RebuildReason::UnprovenNode);
    };
    let Some(resolved_fill) = eff.fills.get(index) else {
        return Err(RebuildReason::UnprovenNode);
    };
    if is_fill_bound(
        ctx.raw_target,
        eff,
        &target_row.occurrence_id,
        index,
        resolved,
    ) {
        return Err(RebuildReason::BoundToToken);
    }
    let (
        PaintKind::Solid {
            color: authored_color,
            token_ref: None,
        },
        PaintKind::Solid {
            color: resolved_color,
            token_ref: None,
        },
    ) = (&authored_fill.kind, &resolved_fill.kind)
    else {
        return Err(RebuildReason::UnprovenNode);
    };
    if authored_fill != resolved_fill || !color_bits_eq(*authored_color, *resolved_color) {
        return Err(RebuildReason::UnprovenNode);
    }
    if !is_visible_paint(authored_fill) {
        return Err(RebuildReason::UnprovenNode);
    }
    let visible_fills = eff.fills.iter().filter(|f| is_visible_paint(f)).count();
    if visible_fills != 1 {
        return Err(RebuildReason::UnprovenNode);
    }
    if eff
        .strokes
        .iter()
        .chain(ctx.raw_target.strokes.iter())
        .any(|s| s.paint.visible && s.paint.opacity > 0.0)
    {
        return Err(RebuildReason::UnprovenNode);
    }

    let new_color = ColorRgba::new(raw_color.r, raw_color.g, raw_color.b, raw_color.a);
    if new_color.a.to_bits() != authored_color.a.to_bits() {
        return Err(RebuildReason::StructureChanges);
    }

    let fill_cmd = find_single_own_solid_fill(list, ctx.target_idx, *authored_color)?;
    if let Some(detail) = list.node_details().get(ctx.target_idx) {
        let Some(paint_detail) = detail.fills.get(index) else {
            return Err(RebuildReason::UnprovenNode);
        };
        match &paint_detail.kind {
            PaintKindDetails::Solid { color, token: None }
                if paint_detail.visible && color_bits_eq(*color, *authored_color) => {}
            _ => return Err(RebuildReason::UnprovenNode),
        }
    }

    let crop = list_crop_rect(list);
    let dirty = match &list.commands[fill_cmd] {
        PaintCmd::FillPath {
            path, transform, ..
        } => match path_box(list, *path, transform) {
            Extent::Known(ink) => {
                let row_box = target_row.scene_bounds.map(f64::from);
                pad_and_clamp_dirty(union_bounds_f64(Some(ink), row_box), crop)
            }
            Extent::Empty => [crop[0], crop[1], crop[0], crop[1]],
            Extent::Unknown => crop,
        },
        _ => crop,
    };

    Ok(PatchPlan::Fill {
        row_index: ctx.target_idx,
        fill_index: index,
        fill_cmd,
        new_color,
        dirty,
    })
}

fn find_single_own_solid_fill(
    list: &DisplayList,
    target_idx: usize,
    old_color: ColorRgba,
) -> Result<usize, RebuildReason> {
    let range = &list.nodes()[target_idx].commands;
    let mut i = range.start as usize + 1;
    let stop = range.end as usize - 1;
    let mut found = None;
    while i < stop {
        match &list.commands[i] {
            PaintCmd::BeginSubtree { end_index, .. } => {
                let end = *end_index as usize;
                if end < i || end >= stop {
                    return Err(RebuildReason::UnprovenScene);
                }
                i = end + 1;
                continue;
            }
            PaintCmd::FillPath {
                paint: ResolvedPaint::Solid(recorded),
                ..
            } if color_bits_eq(*recorded, old_color) => {
                if found.is_some() {
                    return Err(RebuildReason::UnprovenNode);
                }
                found = Some(i);
            }
            PaintCmd::FillPath { .. }
            | PaintCmd::StrokePath { .. }
            | PaintCmd::FillBoolean { .. }
            | PaintCmd::StrokeBoolean { .. }
            | PaintCmd::DrawSvgIcon { .. }
            | PaintCmd::DrawInlineImage { .. }
            | PaintCmd::DropShadow { .. }
            | PaintCmd::InnerShadow { .. }
            | PaintCmd::BackgroundBlur { .. }
            | PaintCmd::Glass { .. }
            | PaintCmd::ApplyNoise { .. } => return Err(RebuildReason::UnprovenNode),
            PaintCmd::PushClip { .. }
            | PaintCmd::PopClip
            | PaintCmd::PushIsolatedLayer { .. }
            | PaintCmd::PopIsolatedLayer
            | PaintCmd::PushPassThroughLayer { .. }
            | PaintCmd::PopPassThroughLayer => {}
            PaintCmd::PushMaskGroup { .. }
            | PaintCmd::BeginMaskContent
            | PaintCmd::PopMaskGroup
            | PaintCmd::EndSubtree => return Err(RebuildReason::UnprovenNode),
        }
        i += 1;
    }
    found.ok_or(RebuildReason::UnprovenNode)
}

fn layer_wraps_range(commands: &[PaintCmd], open_idx: usize, close_idx: usize) -> bool {
    let mut depth: usize = 0;
    for (idx, cmd) in commands
        .iter()
        .enumerate()
        .take(close_idx + 1)
        .skip(open_idx)
    {
        match cmd {
            PaintCmd::PushIsolatedLayer { .. } | PaintCmd::PushPassThroughLayer { .. } => {
                depth += 1;
            }
            PaintCmd::PopIsolatedLayer | PaintCmd::PopPassThroughLayer => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
                if depth == 0 {
                    return idx == close_idx;
                }
            }
            _ => {}
        }
    }
    false
}

fn is_faded_layer_opacity(opacity: f32) -> bool {
    opacity.is_finite()
        && opacity > 0.0
        && opacity.clamp(0.0, 1.0) < 1.0
        && (opacity - 1.0).abs() > OPACITY_ONE_EPS
}

fn is_opacity_bound(
    raw: &NodeRecord,
    eff: &NodeRecord,
    occ_id: &OccurrenceId,
    resolved: &ResolvedView,
) -> bool {
    if effective_binding(&raw.variable_bindings.fields, BindingField::Opacity).is_some()
        || effective_binding(&eff.variable_bindings.fields, BindingField::Opacity).is_some()
    {
        return true;
    }
    resolved
        .bindings
        .node_values
        .get(occ_id)
        .is_some_and(|props| {
            props
                .keys()
                .any(|k| binding_covers_field(k, BindingField::Opacity))
        })
}

fn key_targets_fill_index(key: &str, fills: &[Paint], index: usize) -> bool {
    let Some(BindingKeyTarget::Field(field @ BindingField::Fill(_))) = binding_key(key) else {
        return false;
    };
    bound_paint_slot(key, field)
        .and_then(|slot| slot.index_in(fills, |p| p))
        .is_some_and(|idx| idx == index)
}

fn is_fill_bound(
    raw: &NodeRecord,
    eff: &NodeRecord,
    occ_id: &OccurrenceId,
    index: usize,
    resolved: &ResolvedView,
) -> bool {
    if matches!(
        raw.fills.get(index).map(|p| &p.kind),
        Some(PaintKind::Solid {
            token_ref: Some(_),
            ..
        })
    ) || matches!(
        eff.fills.get(index).map(|p| &p.kind),
        Some(PaintKind::Solid {
            token_ref: Some(_),
            ..
        })
    ) {
        return true;
    }
    if effective_binding(&raw.variable_bindings.fields, BindingField::Fill(index)).is_some()
        || effective_binding(&eff.variable_bindings.fields, BindingField::Fill(index)).is_some()
    {
        return true;
    }
    if raw
        .variable_bindings
        .fields
        .keys()
        .any(|k| key_targets_fill_index(k, &raw.fills, index))
        || eff
            .variable_bindings
            .fields
            .keys()
            .any(|k| key_targets_fill_index(k, &eff.fills, index))
    {
        return true;
    }
    if resolved
        .bindings
        .node_values
        .get(occ_id)
        .is_some_and(|props| {
            props
                .keys()
                .any(|k| key_targets_fill_index(k, &eff.fills, index))
        })
    {
        return true;
    }
    for key in fallback_binding_keys(raw, occ_id) {
        if let Some(props) = resolved.bindings.node_values.get(&key)
            && props.keys().any(|k| {
                raw.variable_bindings.fields.contains_key(k)
                    && key_targets_fill_index(k, &raw.fills, index)
            })
        {
            return true;
        }
    }
    false
}

fn has_fill_style_snapshot(
    node: &NodeRecord,
    styles: &BTreeMap<String, ResolvedStyleSnapshot>,
    is_fallback: bool,
) -> bool {
    let allow = |k: &str| !is_fallback || node.style_refs.contains_key(k);
    ["fill", "fills", "fill_style", "fillStyle", "paint"]
        .into_iter()
        .any(|k| allow(k) && styles.get(k).is_some_and(|s| !s.paints.is_empty()))
        || styles.iter().any(|(k, s)| {
            allow(k) && !is_stroke_style_key(k) && s.style_kind == "paint" && !s.paints.is_empty()
        })
}

fn has_shared_fill_style(
    doc: &AkDesignDocument,
    raw: &NodeRecord,
    occ_id: &OccurrenceId,
    resolved: &ResolvedView,
) -> bool {
    if let Some(styles) = resolved.bindings.resolved_styles.get(occ_id)
        && has_fill_style_snapshot(raw, styles, false)
    {
        return true;
    }
    for key in fallback_binding_keys(raw, occ_id) {
        if let Some(styles) = resolved.bindings.resolved_styles.get(&key)
            && has_fill_style_snapshot(raw, styles, true)
        {
            return true;
        }
    }
    raw.style_refs.iter().any(|(slot, name)| {
        matches!(
            slot.as_str(),
            "fill" | "fills" | "fill_style" | "fillStyle" | "paint"
        ) || (!is_stroke_style_key(slot)
            && doc
                .styles
                .get(name)
                .or_else(|| doc.styles.values().find(|s| s.name == *name))
                .is_some_and(|s| !s.paints.is_empty()))
    })
}

fn color_bits_eq(a: ColorRgba, b: ColorRgba) -> bool {
    a.r.to_bits() == b.r.to_bits()
        && a.g.to_bits() == b.g.to_bits()
        && a.b.to_bits() == b.b.to_bits()
        && a.a.to_bits() == b.a.to_bits()
}
