use serde::{Deserialize, Serialize};

use crate::ir::{
    AkDesignDocument, InstanceOverride, NodeId, NodeKind, NodeRecord, OccurrenceId, OverrideValue,
    Paint, PaintKind, ResolvedView, TextData,
};

use super::SubtreeArena;
use super::merkle::merkle_kind_tag;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OverrideEligibility {
    Eligible { overrides: Vec<InstanceOverride> },
    Ineligible { reason: String },
}

fn fills_are_compatible_solid_override(tmpl: &[Paint], cand: &[Paint]) -> Result<(), String> {
    if tmpl.len() != cand.len() {
        return Err(format!(
            "fill count differs ({} vs {})",
            tmpl.len(),
            cand.len()
        ));
    }
    for (idx, (tp, cp)) in tmpl.iter().zip(cand.iter()).enumerate() {
        if tp == cp {
            continue;
        }
        if tp.blend_mode != cp.blend_mode {
            return Err(format!(
                "fill[{idx}] blend_mode differs ({:?} vs {:?})",
                tp.blend_mode, cp.blend_mode
            ));
        }
        match (&tp.kind, &cp.kind) {
            (PaintKind::Solid { .. }, PaintKind::Solid { .. }) => {}
            _ => {
                return Err(format!(
                    "fill[{idx}] has non-solid or incompatible gradient/media structure"
                ));
            }
        }
    }
    Ok(())
}

fn check_text_override(
    tmpl: Option<&TextData>,
    cand: Option<&TextData>,
    target_path: &str,
    overrides: &mut Vec<InstanceOverride>,
) -> Result<(), String> {
    match (tmpl, cand) {
        (None, None) => Ok(()),
        (Some(t), Some(c)) => {
            if t.default_style != c.default_style {
                return Err("typography default_style differs".to_owned());
            }
            if t.runs != c.runs {
                return Err("text runs styling differs".to_owned());
            }
            if t.align != c.align
                || t.align_vertical != c.align_vertical
                || t.auto_resize != c.auto_resize
                || (t.paragraph_spacing - c.paragraph_spacing).abs() > 1e-4
                || t.hanging_punctuation != c.hanging_punctuation
                || (t.paragraph_indent - c.paragraph_indent).abs() > 1e-4
                || t.list != c.list
                || t.max_lines != c.max_lines
                || t.no_fill != c.no_fill
            {
                return Err("text layout/formatting differs".to_owned());
            }
            if t.content != c.content {
                if target_path.is_empty() {
                    return Err(
                        "root-level text differs (instance overrides apply to child paths only)"
                            .to_owned(),
                    );
                }
                overrides.push(InstanceOverride {
                    target_path: target_path.to_owned(),
                    value: OverrideValue::Text(c.content.clone()),
                });
            }
            Ok(())
        }
        _ => Err("text presence differs".to_owned()),
    }
}

fn f32_eq(a: f32, b: f32) -> bool {
    if a.is_nan() && b.is_nan() {
        return true;
    }
    (a - b).abs() <= 1e-4
}

fn child_path_segment(tmpl: &NodeRecord, idx: usize) -> String {
    if let Some(sid) = &tmpl.source_id
        && !sid.as_str().is_empty()
    {
        sid.as_str().to_owned()
    } else if !tmpl.id.as_str().is_empty() {
        tmpl.id.as_str().to_owned()
    } else if !tmpl.name.is_empty() {
        tmpl.name.clone()
    } else {
        idx.to_string()
    }
}

fn check_arena_pair(
    tmpl_arena: &SubtreeArena<'_>,
    tmpl_idx: usize,
    cand_arena: &SubtreeArena<'_>,
    cand_idx: usize,
    path: &str,
    overrides: &mut Vec<InstanceOverride>,
) -> Result<(), String> {
    let t_entry = &tmpl_arena.nodes[tmpl_idx];
    let c_entry = &cand_arena.nodes[cand_idx];
    let t = t_entry.node;
    let c = c_entry.node;
    let loc = if path.is_empty() { "root" } else { path };

    if merkle_kind_tag(t.kind) != merkle_kind_tag(c.kind) {
        return Err(format!(
            "{loc}: node kind differs ({:?} vs {:?})",
            t.kind, c.kind
        ));
    }
    if t_entry.children.len() != c_entry.children.len() {
        return Err(format!(
            "{loc}: child count differs ({} vs {})",
            t_entry.children.len(),
            c_entry.children.len()
        ));
    }
    if t.blend_mode != c.blend_mode {
        return Err(format!(
            "{loc}: blend_mode differs ({:?} vs {:?})",
            t.blend_mode, c.blend_mode
        ));
    }
    if !f32_eq(t.opacity, c.opacity) {
        return Err(format!(
            "{loc}: opacity differs ({} vs {})",
            t.opacity, c.opacity
        ));
    }
    if !f32_eq(t.width, c.width) || !f32_eq(t.height, c.height) {
        return Err(format!(
            "{loc}: dimensions differ ({}x{} vs {}x{})",
            t.width, t.height, c.width, c.height
        ));
    }
    let linear_tf_eq = f32_eq(t.transform.m00, c.transform.m00)
        && f32_eq(t.transform.m01, c.transform.m01)
        && f32_eq(t.transform.m10, c.transform.m10)
        && f32_eq(t.transform.m11, c.transform.m11);
    let translation_eq = path.is_empty()
        || (f32_eq(t.transform.m02, c.transform.m02) && f32_eq(t.transform.m12, c.transform.m12));
    if !linear_tf_eq || !translation_eq {
        return Err(format!("{loc}: transform differs"));
    }
    if t.clips_content != c.clips_content
        || t.is_mask != c.is_mask
        || t.mask_kind != c.mask_kind
        || !f32_eq(t.rotation, c.rotation)
        || t.flip_x != c.flip_x
        || t.flip_y != c.flip_y
        || t.matrix != c.matrix
    {
        return Err(format!("{loc}: transform/mask/clip property differs"));
    }
    if t.constraints != c.constraints
        || t.auto_layout != c.auto_layout
        || t.layout_sizing_h != c.layout_sizing_h
        || t.layout_sizing_v != c.layout_sizing_v
        || !f32_eq(t.layout_grow, c.layout_grow)
        || t.align_self != c.align_self
        || t.layout_positioning_absolute != c.layout_positioning_absolute
        || t.min_width != c.min_width
        || t.proportions != c.proportions
        || t.documentation != c.documentation
        || t.guides != c.guides
        || t.max_width != c.max_width
        || t.min_height != c.min_height
        || t.max_height != c.max_height
        || t.grid_placement != c.grid_placement
    {
        return Err(format!("{loc}: layout property differs"));
    }
    if t.stated_defaults != c.stated_defaults {
        return Err(format!("{loc}: stated opacity or radius differs"));
    }
    if t.corner_radii != c.corner_radii || !f32_eq(t.corner_smoothing, c.corner_smoothing) {
        return Err(format!("{loc}: corner_radii/smoothing differs"));
    }
    if t.strokes != c.strokes
        || t.stroke_weights != c.stroke_weights
        || t.stroke_look != c.stroke_look
    {
        return Err(format!("{loc}: strokes differ"));
    }
    if t.effects != c.effects {
        return Err(format!("{loc}: effects differ"));
    }
    if t.export_presets != c.export_presets {
        return Err(format!("{loc}: export presets differ"));
    }
    if t.vector != c.vector
        || t.boolean_op != c.boolean_op
        || t.ellipse_arc != c.ellipse_arc
        || t.polygon_sides != c.polygon_sides
        || t.star_inner_radius != c.star_inner_radius
    {
        return Err(format!("{loc}: geometry property differs"));
    }
    if t.variable_bindings != c.variable_bindings
        || t.style_refs != c.style_refs
        || t.pinned_modes != c.pinned_modes
    {
        return Err(format!("{loc}: token/style bindings differ"));
    }
    if t.slot_name != c.slot_name {
        return Err(format!(
            "{loc}: slot_name differs ({:?} vs {:?})",
            t.slot_name, c.slot_name
        ));
    }
    if t_entry.effective_component_id != c_entry.effective_component_id {
        return Err(format!(
            "{loc}: component_id differs ({:?} vs {:?})",
            t_entry.effective_component_id, c_entry.effective_component_id
        ));
    }
    if t.instance_overrides != c.instance_overrides {
        return Err(format!("{loc}: instance_overrides differ"));
    }
    if t_entry.slot_fills_digest != c_entry.slot_fills_digest {
        return Err(format!("{loc}: slot_fills differ"));
    }

    if t.fills != c.fills {
        if path.is_empty() {
            return Err(format!(
                "{loc}: root-level fills differ (instance overrides apply to child paths only)"
            ));
        }
        if let Err(reason) = fills_are_compatible_solid_override(&t.fills, &c.fills) {
            return Err(format!("{loc}: {reason}"));
        }
        overrides.push(InstanceOverride {
            target_path: path.to_owned(),
            value: OverrideValue::Fills(c.fills.clone()),
        });
    }

    if let Err(reason) = check_text_override(t.text.as_ref(), c.text.as_ref(), path, overrides) {
        return Err(format!("{loc}: {reason}"));
    }

    if t.visible != c.visible {
        if path.is_empty() {
            return Err(format!(
                "{loc}: root-level visible differs (instance overrides apply to child paths only)"
            ));
        }
        overrides.push(InstanceOverride {
            target_path: path.to_owned(),
            value: OverrideValue::Visible(c.visible),
        });
    }

    if t.icon_name != c.icon_name {
        if path.is_empty() {
            return Err(format!(
                "{loc}: root-level icon_name differs (instance overrides apply to child paths only)"
            ));
        }
        match &c.icon_name {
            Some(icon) if t.kind == NodeKind::Icon || t.icon_name.is_some() => {
                overrides.push(InstanceOverride {
                    target_path: path.to_owned(),
                    value: OverrideValue::Icon(icon.clone()),
                });
            }
            _ => return Err(format!("{loc}: incompatible icon_name difference")),
        }
    }

    if t.image_asset != c.image_asset {
        if path.is_empty() {
            return Err(format!(
                "{loc}: root-level image_asset differs (instance overrides apply to child paths only)"
            ));
        }
        match &c.image_asset {
            Some(asset) if t.kind == NodeKind::Image || t.image_asset.is_some() => {
                overrides.push(InstanceOverride {
                    target_path: path.to_owned(),
                    value: OverrideValue::ImageAsset(asset.clone()),
                });
            }
            _ => return Err(format!("{loc}: incompatible image_asset difference")),
        }
    }

    for (child_pos, (&t_child, &c_child)) in t_entry
        .children
        .iter()
        .zip(c_entry.children.iter())
        .enumerate()
    {
        let seg = child_path_segment(tmpl_arena.nodes[t_child].node, child_pos);
        let child_path = if path.is_empty() {
            seg
        } else {
            format!("{path}/{seg}")
        };
        check_arena_pair(
            tmpl_arena,
            t_child,
            cand_arena,
            c_child,
            &child_path,
            overrides,
        )?;
    }

    Ok(())
}

pub(super) fn check_arena_eligibility(
    tmpl_arena: &SubtreeArena<'_>,
    tmpl_root: usize,
    cand_arena: &SubtreeArena<'_>,
    cand_root: usize,
) -> OverrideEligibility {
    if !tmpl_arena.nodes[tmpl_root].complete {
        return OverrideEligibility::Ineligible {
            reason: "template subtree was truncated or incomplete".to_owned(),
        };
    }
    if !cand_arena.nodes[cand_root].complete {
        return OverrideEligibility::Ineligible {
            reason: "candidate subtree was truncated or incomplete".to_owned(),
        };
    }
    let mut overrides = Vec::new();
    match check_arena_pair(
        tmpl_arena,
        tmpl_root,
        cand_arena,
        cand_root,
        "",
        &mut overrides,
    ) {
        Ok(()) => {
            debug_assert!(overrides.iter().all(|ov| !ov.target_path.is_empty()));
            OverrideEligibility::Eligible { overrides }
        }
        Err(reason) => OverrideEligibility::Ineligible { reason },
    }
}

pub fn check_override_eligibility(
    doc: &AkDesignDocument,
    template_id: &NodeId,
    resolved: &ResolvedView,
    candidate_occ: &OccurrenceId,
) -> OverrideEligibility {
    let Some(tmpl_arena) = SubtreeArena::from_doc_root(doc, template_id) else {
        return OverrideEligibility::Ineligible {
            reason: format!("template `{template_id}` not found in document"),
        };
    };
    let Some(cand_arena) = SubtreeArena::from_resolved_root(doc, resolved, candidate_occ) else {
        return OverrideEligibility::Ineligible {
            reason: format!("candidate `{candidate_occ}` not found in resolved view"),
        };
    };
    check_arena_eligibility(&tmpl_arena, 0, &cand_arena, 0)
}
